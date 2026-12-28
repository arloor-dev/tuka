use chrono::{DateTime, Utc};
use semver::Version;
use serde::Deserialize;
use std::{env, fs, path::Path, process::Command};

#[derive(Deserialize)]
struct Manifest {
    package: Package,
}
#[derive(Deserialize)]
struct Package {
    version: String,
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    let manifest = Path::new("../../desktop/Cargo.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    for name in [
        "APP_RELEASE_TAG",
        "APP_GIT_SHA",
        "APP_GIT_DIRTY",
        "SOURCE_DATE_EPOCH",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let desktop: Manifest = toml::from_str(&fs::read_to_string(manifest).unwrap()).unwrap();
    let base = Version::parse(&desktop.package.version).unwrap();
    let head = git(&["rev-parse", "HEAD"]);
    let sha = env::var("APP_GIT_SHA")
        .ok()
        .or_else(|| head.clone())
        .unwrap_or_default();
    let sha = if sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        &sha
    } else {
        "unknown"
    };
    let short = &sha[..sha.len().min(10)];
    let dirty = env::var("APP_GIT_DIRTY")
        .map(|v| !matches!(v.as_str(), "0" | "false"))
        .unwrap_or_else(|_| {
            git(&["status", "--porcelain", "--untracked-files=normal"])
                .is_some_and(|v| !v.is_empty())
        });
    if head.is_some() {
        // Neither a clean tag nor a dirty working tree is a stable input
        // across cargo invocations. Recompute even if HEAD hasn't moved.
        println!("cargo:rerun-if-changed=target/.git-worktree-version");
    }
    let tag = format!("v{base}");
    let tags = env::var("APP_RELEASE_TAG")
        .ok()
        .or_else(|| git(&["tag", "--points-at", "HEAD"]))
        .unwrap_or_default();
    let exact = tags.lines().any(|v| {
        v == tag
            || v.strip_prefix(&tag)
                .is_some_and(|s| s.starts_with('+') && Version::parse(&v[1..]).is_ok())
    });
    let version = if exact && !dirty && head.as_deref().is_none_or(|v| v.starts_with(sha)) {
        base.to_string()
    } else {
        let distance = git(&[
            "describe",
            "--tags",
            "--match",
            "v[0-9]*",
            "--long",
            "--first-parent",
        ])
        .and_then(|v| v.rsplit('-').nth(1)?.parse::<usize>().ok())
        .or_else(|| git(&["rev-list", "--count", "HEAD"]).and_then(|s| s.parse().ok()))
        .unwrap_or_default();
        format!(
            "{base}+dev.{distance}.g{short}{}",
            if dirty { ".dirty" } else { "" }
        )
    };
    let built = env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| DateTime::from_timestamp(v.parse().ok()?, 0))
        .unwrap_or_else(Utc::now);
    let target = env::var("TARGET").unwrap();
    let crypto = if target.contains("apple") {
        "commoncrypto"
    } else {
        "openssl"
    };
    println!("cargo:rustc-env=APP_VERSION={version}");
    println!("cargo:rustc-env=APP_GIT_SHA={sha}");
    println!("cargo:rustc-env=APP_BUILD_TARGET={target}");
    println!("cargo:rustc-env=APP_BUILD_FEATURES=rust-runtime,sqlcipher,{crypto}");
    println!("cargo:rustc-env=APP_BUILD_TIME={}", built.format("%FT%TZ"));
}
