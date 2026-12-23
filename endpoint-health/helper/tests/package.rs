//! The package under `package/` loads, and its pins match the pin file.

use ed25519_dalek::SigningKey;
use nodeterm_plugin_api::trust::{PublisherKey, TrustStore, key_id};
use nodeterm_plugin_api::{ValidatedPlugin, build_package, load};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn load_package() -> ValidatedPlugin {
    let key = SigningKey::from_bytes(&[7; 32]);
    let zip = build_package(&root().join("package"), Some(&key));
    let public_key = key.verifying_key().to_bytes();
    let mut store = TrustStore::default();
    store.keys.insert(
        key_id(&public_key),
        PublisherKey {
            public_key,
            revoked: false,
        },
    );
    load(&zip, &store).unwrap_or_else(|e| panic!("package does not validate: {e}"))
}

#[test]
fn package_validates() {
    let p = load_package();
    assert_eq!(p.manifest().id.as_str(), "com.meshdesk.endpoint-health");
    assert!(p.warnings().is_empty(), "{:?}", p.warnings());

    let helper = p.helper().expect("a helper block");
    let ops: BTreeSet<&str> = helper.operations.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        ops,
        BTreeSet::from(["refresh", "add-endpoint", "remove-endpoint", "list"])
    );
    let checks: BTreeSet<&str> = helper.checks.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(checks, BTreeSet::from(["reachable"]));
}

#[test]
fn package_pins_match_helper_pin_file() {
    let p = load_package();
    let pins = std::fs::read_to_string(root().join("signing/pins.txt")).unwrap();
    let pins: Vec<&str> = pins
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let declared = &p
        .manifest()
        .local_helper
        .as_ref()
        .expect("a local_helper block")
        .signer_spki_sha256;
    assert_eq!(
        declared.iter().map(String::as_str).collect::<Vec<_>>(),
        pins
    );
}
