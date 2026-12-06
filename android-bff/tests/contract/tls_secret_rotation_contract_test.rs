#[test]
fn deploy_manifest_contains_tls_secret_mount_contract() {
    let manifest = include_str!("../../deploy/k8s/android-bff.yaml");
    assert!(manifest.contains("name: android-bff-tls"));
    assert!(manifest.contains("TLS_ENABLED"));
    assert!(manifest.contains("TLS_CERT_PATH"));
    assert!(manifest.contains("TLS_KEY_PATH"));
    assert!(manifest.contains("tls.crt"));
    assert!(manifest.contains("tls.key"));
}

#[test]
fn rotation_contract_uses_rollout_restart_model() {
    let contract =
        include_str!("../../specs/002-tls-secret-support/contracts/tls-runtime-contract.yaml");
    assert!(contract.contains("mechanism: update-secret-and-rollout-restart"));
    assert!(contract.contains("tls_rotation_applied"));
}
