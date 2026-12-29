use semver::Version;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubReleaseAsset {
    pub name: String,
    #[serde(rename = "browserDownloadUrl")]
    pub browser_download_url: String,
    pub size: i64,
    #[serde(rename = "contentType", skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppReleaseCheckResult {
    #[serde(rename = "currentVersion")]
    pub current_version: String,
    #[serde(rename = "currentVersionCode", skip_serializing_if = "Option::is_none")]
    pub current_version_code: Option<u64>,
    #[serde(rename = "latestVersion")]
    pub latest_version: String,
    #[serde(rename = "latestChannel")]
    pub latest_channel: UpdateChannel,
    #[serde(rename = "latestVersionCode", skip_serializing_if = "Option::is_none")]
    pub latest_version_code: Option<u64>,
    #[serde(rename = "latestTagName")]
    pub latest_tag_name: String,
    #[serde(rename = "releaseName")]
    pub release_name: String,
    #[serde(rename = "releasePageUrl")]
    pub release_page_url: String,
    #[serde(rename = "publishedAt", skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    pub body: String,
    #[serde(rename = "hasUpdate")]
    pub has_update: bool,
    #[serde(rename = "apkAsset", skip_serializing_if = "Option::is_none")]
    pub apk_asset: Option<GithubReleaseAsset>,
}

#[derive(Debug, Clone)]
pub struct ReleaseBinary {
    pub filename: String,
    pub content_type: String,
    pub bytes: bytes::Bytes,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GithubApiReleaseAsset {
    pub url: Option<String>,
    pub name: Option<String>,
    pub browser_download_url: Option<String>,
    pub size: Option<i64>,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GithubApiRelease {
    pub tag_name: Option<String>,
    pub name: Option<String>,
    pub html_url: Option<String>,
    pub body: Option<String>,
    pub published_at: Option<String>,
    pub draft: Option<bool>,
    pub prerelease: Option<bool>,
    pub assets: Option<Vec<GithubApiReleaseAsset>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Alpha,
}

impl UpdateChannel {
    pub fn from_version(version: &str) -> Option<Self> {
        let version = Version::parse(version).ok()?;
        if version.pre.is_empty() {
            return Some(Self::Stable);
        }
        let n = version.pre.as_str().strip_prefix("alpha.")?;
        (!n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())).then_some(Self::Alpha)
    }
}

pub fn extract_semver(version_like: &str) -> Option<String> {
    let mut version =
        Version::parse(version_like.strip_prefix('v').unwrap_or(version_like)).ok()?;
    version.build = semver::BuildMetadata::EMPTY;
    Some(version.to_string())
}

pub fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| Version::parse(s).unwrap_or_else(|_| Version::new(0, 0, 0));
    parse(a).cmp_precedence(&parse(b))
}

/// Parse Android `versionCode` from SemVer build metadata.
///
/// Supported tags:
/// - legacy: `v1.1.20+code.215`
/// - unified: `v0.1.10+android.code.216`
///
/// The numeric code MUST be the last `code.N` identifier so platform metadata
/// (`android`) can sit in front of it. SemVer only allows one `+`, so this is
/// `.code.N` rather than a second `+code.N`.
pub fn extract_version_code(tag_name: &str) -> Option<u64> {
    let (_, metadata) = tag_name.split_once('+')?;
    let value = metadata
        .strip_prefix("android.code.")
        .or_else(|| metadata.strip_prefix("code."))?;
    if value.is_empty() || !value.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|n| *n > 0)
}

/// Android GitHub releases are identified by a trailing `code.N` metadata
/// identifier, not merely a `v` prefix. This keeps `vX.Y.Z+macos` /
/// `vX.Y.Z+windows` out of APK update checks.
pub fn is_android_release_tag(tag_name: &str, tag_prefix: &str) -> bool {
    android_version(tag_name, tag_prefix).is_some()
}

pub fn android_version(tag: &str, prefix: &str) -> Option<String> {
    extract_version_code(tag)?;
    let raw = tag.strip_prefix(prefix)?;
    let mut version = Version::parse(if prefix.is_empty() {
        raw.strip_prefix('v').unwrap_or(raw)
    } else {
        raw
    })
    .ok()?;
    version.build = semver::BuildMetadata::EMPTY;
    let version = version.to_string();
    UpdateChannel::from_version(&version)?;
    Some(version)
}

pub fn pick_release_version(release: &GithubApiRelease) -> Option<String> {
    release
        .tag_name
        .as_deref()
        .and_then(extract_semver)
        .or_else(|| release.name.as_deref().and_then(extract_semver))
}

pub fn pick_release_version_code(release: &GithubApiRelease) -> Option<u64> {
    release.tag_name.as_deref().and_then(extract_version_code)
}

pub fn pick_apk_asset(
    release: &GithubApiRelease,
    target_asset_name: &str,
    version: &str,
) -> Option<GithubReleaseAsset> {
    let assets = release.assets.as_ref()?;
    let target = target_asset_name.to_lowercase();
    let normalized = version.to_lowercase();

    let candidates = assets
        .iter()
        .filter(|a| {
            a.name
                .as_deref()
                .map(|n| n.to_lowercase().ends_with(".apk"))
                .unwrap_or(false)
                && a.browser_download_url.is_some()
        })
        .collect::<Vec<_>>();

    let preferred = candidates
        .iter()
        .find(|a| {
            a.name
                .as_deref()
                .map(|n| n.eq_ignore_ascii_case(&target))
                .unwrap_or(false)
        })
        .or_else(|| {
            candidates.iter().find(|a| {
                a.name
                    .as_deref()
                    .map(|n| n.to_lowercase().contains(&normalized))
                    .unwrap_or(false)
            })
        })
        .or_else(|| candidates.first())?;

    Some(GithubReleaseAsset {
        name: preferred
            .name
            .clone()
            .unwrap_or_else(|| target_asset_name.to_string()),
        browser_download_url: preferred.browser_download_url.clone().unwrap_or_default(),
        size: preferred.size.unwrap_or(0),
        content_type: preferred.content_type.clone(),
    })
}

pub fn pick_apk_asset_api_url(
    release: &GithubApiRelease,
    target_asset_name: &str,
    version: &str,
) -> Option<String> {
    let selected_asset = pick_apk_asset(release, target_asset_name, version)?;
    release
        .assets
        .as_ref()?
        .iter()
        .find(|asset| {
            asset
                .name
                .as_deref()
                .map(|name| name.eq_ignore_ascii_case(&selected_asset.name))
                .unwrap_or(false)
        })
        .and_then(|asset| asset.url.clone())
}
