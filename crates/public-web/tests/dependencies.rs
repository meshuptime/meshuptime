#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Design D14 and F7: the crate reaches data only through application services, so its
//! dependencies name no API, storage or Corrosion crate. Only `[dependencies]` count: the tests
//! build a board over the memory store.

#[test]
fn public_web_depends_on_no_storage_or_api_crate() {
    let manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let manifest: toml::Table = manifest.parse().unwrap();
    let dependencies = manifest["dependencies"].as_table().unwrap();
    let first_party: Vec<&str> = dependencies
        .keys()
        .map(String::as_str)
        .filter(|name| name.starts_with("meshuptime-") || name.starts_with("corrosion"))
        .collect();
    assert_eq!(
        first_party,
        [
            "meshuptime-application",
            "meshuptime-auth",
            "meshuptime-domain",
            "meshuptime-observability",
        ],
        "public-web may depend on application, domain, auth and observability only"
    );
    for forbidden in [
        "meshuptime-api",
        "meshuptime-storage",
        "meshuptime-storage-corrosion",
        "corrosion-client",
    ] {
        assert!(!dependencies.contains_key(forbidden), "{forbidden}");
    }
    // No first-party crate is reached under another name either.
    for (name, spec) in dependencies {
        if let Some(path) = spec.get("path").and_then(|p| p.as_str()) {
            assert!(
                ["../application", "../auth", "../domain", "../observability"].contains(&path),
                "{name} at {path}"
            );
        }
    }
}
