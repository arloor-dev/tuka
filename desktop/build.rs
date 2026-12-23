fn main() {
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=macos/credentials/client.m");
        println!("cargo:rerun-if-changed=macos/credentials/protocol.h");
        cc::Build::new()
            .file("macos/credentials/client.m")
            .flag("-fobjc-arc")
            .flag("-mmacosx-version-min=12.0")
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
