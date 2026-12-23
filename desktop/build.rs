fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    if os == "windows" || os == "macos" {
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let sdk = out.join("vt");
        let windows = os == "windows";
        if windows {
            assert_eq!(
                std::env::var("CARGO_CFG_TARGET_ARCH").unwrap(),
                "x86_64",
                "Windows terminal SDK requires x64"
            );
        }
        println!("cargo:rerun-if-changed=terminal_libs.py");
        println!("cargo:rerun-if-env-changed=TUKA_TERMINAL_ARCHIVES");
        println!("cargo:rerun-if-changed=src/terminal/ghostty/bridge.c");
        let status = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
            .args(["terminal_libs.py", &os])
            .arg(&sdk)
            .status()
            .expect("Python 3 is required to prepare the terminal SDK");
        assert!(status.success(), "Failed to prepare the terminal SDK");
        cc::Build::new()
            .file("src/terminal/ghostty/bridge.c")
            .include(sdk.join("Headers"))
            .flag_if_supported(if windows { "/std:c11" } else { "-std=c11" })
            .compile("tuka_vt");
        println!("cargo:rustc-link-search=native={}", sdk.display());
        // Cargo places OUT_DIR below build/<package>[/<hash>]/out.
        let profile = out
            .ancestors()
            .find(|dir| dir.ends_with("build"))
            .unwrap()
            .parent()
            .unwrap();
        if windows {
            println!("cargo:rustc-link-lib=dylib=ghostty-vt");
            for dir in [profile.to_owned(), profile.join("deps")] {
                std::fs::create_dir_all(&dir).unwrap();
                for file in ["ghostty-vt.dll", "conpty.dll", "OpenConsole.exe"] {
                    let dest = dir.join(file);
                    if std::fs::read(&dest).ok() != Some(std::fs::read(sdk.join(file)).unwrap()) {
                        std::fs::copy(sdk.join(file), dest).unwrap();
                    }
                }
            }
        } else {
            println!("cargo:rustc-link-lib=static=ghostty-vt");
            println!("cargo:rerun-if-changed=macos/permissions");
            println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
            let status = std::process::Command::new("bash")
                .arg("macos/permissions/build.sh")
                .arg(profile)
                .status()
                .expect("bash is required to prepare TukaPermissions");
            assert!(
                status.success(),
                "Failed to prepare the PermissionFlow bridge"
            );
        }
    }
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=macos/credentials/client.m");
        println!("cargo:rerun-if-changed=macos/credentials/protocol.h");
        cc::Build::new()
            .file("macos/credentials/client.m")
            .flag("-fobjc-arc")
            .flag("-mmacosx-version-min=14.0")
            .compile("tuka_credential_client");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=Security");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=tuka.rc");
        println!("cargo:rerun-if-changed=assets/tuka.ico");
        embed_resource::compile_for("tuka.rc", ["tuka"], embed_resource::NONE)
            .manifest_required()
            .expect("embed the Tuka window and executable icon");
    }

    // GPUI's unoptimized Windows layout and rendering frames exceed the default
    // MSVC main-thread stack during initial workspace rendering.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("PROFILE").as_deref() == Ok("debug")
    {
        println!("cargo:rustc-link-arg-bin=tuka=/STACK:16777216");
    }
}
