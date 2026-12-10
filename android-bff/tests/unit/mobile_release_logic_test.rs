use android_bff::domain::release::{
    compare_semver, extract_semver, extract_version_code, is_android_release_tag, pick_apk_asset,
    pick_apk_asset_api_url, pick_release_version, pick_release_version_code, GithubApiRelease,
    GithubApiReleaseAsset,
};

#[test]
fn extract_semver_handles_tag_prefix() {
    assert_eq!(extract_semver("v1.2.3"), Some("1.2.3".to_string()));
}

#[test]
fn compare_semver_orders_versions() {
    assert!(compare_semver("1.2.0", "1.1.9").is_gt());
    assert!(compare_semver("1.2.0", "1.2.0").is_eq());
    assert!(compare_semver("1.2.0", "2.0.0").is_lt());
}

#[test]
fn extracts_version_code_from_release_tag() {
    assert_eq!(extract_version_code("v1.2.3+code.123"), Some(123));
    assert_eq!(
        extract_version_code("v0.1.10+android.code.216"),
        Some(216)
    );
    assert_eq!(extract_version_code("v1.2.3"), None);
    assert_eq!(extract_version_code("v1.2.3+code.invalid"), None);
    assert_eq!(extract_version_code("v0.1.10+macos"), None);
}

#[test]
fn android_release_tag_requires_code_metadata() {
    assert!(is_android_release_tag("v1.1.20+code.214", "v"));
    assert!(is_android_release_tag("v0.1.10+android.code.216", "v"));
    assert!(!is_android_release_tag("v0.1.10+macos", "v"));
    assert!(!is_android_release_tag("v0.1.10+windows", "v"));
    assert!(!is_android_release_tag("macos-v0.1.10", "v"));
    assert!(!is_android_release_tag("v0.1.10", "v"));
}

#[test]
fn pick_apk_asset_prefers_target_name() {
    let release = GithubApiRelease {
        tag_name: Some("v1.0.0+code.100".to_string()),
        name: Some("v1.0.0".to_string()),
        html_url: None,
        body: None,
        published_at: None,
        draft: Some(false),
        prerelease: Some(false),
        assets: Some(vec![
            GithubApiReleaseAsset {
                url: None,
                name: Some("other.apk".to_string()),
                browser_download_url: Some("https://example/other.apk".to_string()),
                size: Some(1),
                content_type: None,
            },
            GithubApiReleaseAsset {
                url: None,
                name: Some("release.apk".to_string()),
                browser_download_url: Some("https://example/release.apk".to_string()),
                size: Some(2),
                content_type: None,
            },
        ]),
    };

    let version = pick_release_version(&release).expect("version");
    let version_code = pick_release_version_code(&release).expect("version code");
    assert_eq!(version_code, 100);
    let asset = pick_apk_asset(&release, "release.apk", &version).expect("asset");
    assert_eq!(asset.name, "release.apk");
}

#[test]
fn pick_apk_asset_api_url_prefers_target_name() {
    let release = GithubApiRelease {
        tag_name: Some("v1.0.0".to_string()),
        name: Some("v1.0.0".to_string()),
        html_url: None,
        body: None,
        published_at: None,
        draft: Some(false),
        prerelease: Some(false),
        assets: Some(vec![
            GithubApiReleaseAsset {
                url: Some(
                    "https://api.github.com/repos/example/repo/releases/assets/1".to_string(),
                ),
                name: Some("other.apk".to_string()),
                browser_download_url: Some("https://example/other.apk".to_string()),
                size: Some(1),
                content_type: None,
            },
            GithubApiReleaseAsset {
                url: Some(
                    "https://api.github.com/repos/example/repo/releases/assets/2".to_string(),
                ),
                name: Some("release.apk".to_string()),
                browser_download_url: Some("https://example/release.apk".to_string()),
                size: Some(2),
                content_type: None,
            },
        ]),
    };

    let version = pick_release_version(&release).expect("version");
    let api_url = pick_apk_asset_api_url(&release, "release.apk", &version).expect("api url");
    assert_eq!(
        api_url,
        "https://api.github.com/repos/example/repo/releases/assets/2"
    );
}
