#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The shared repository contract, run against the in-memory store.

use meshuptime_storage::contract;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{MonitorRepository, StorageError};

#[tokio::test]
async fn memory_store_passes_the_contract() {
    contract::run_all(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn failure_injection_maps_to_unavailable() {
    let store = MemoryStore::new();
    store.set_failure(Some(StorageError::Unavailable("injected".into())));
    assert_eq!(
        store.count_monitors().await,
        Err(StorageError::Unavailable("injected".into()))
    );
    store.set_failure(None);
    assert_eq!(store.count_monitors().await, Ok(0));
}

#[tokio::test]
async fn memory_store_passes_the_auth_contract() {
    contract::run_auth_all(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn invalid_credential_row_is_returned_as_err() {
    use meshuptime_storage::UserRepository;
    let store = MemoryStore::new();
    store.inject_invalid_credential(&contract::credential_id(77).to_string());
    let got = store
        .get_credential(contract::credential_id(77))
        .await
        .unwrap();
    assert!(matches!(got, Some(Err(_))), "{got:?}");
}

#[tokio::test]
async fn memory_store_passes_the_mesh_registry_contract() {
    contract::run_mesh_all(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn memory_store_passes_the_monitoring_state_contract() {
    contract::run_monitoring_all(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn memory_store_passes_the_alerting_contract() {
    contract::run_alerting_all(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn invalid_incident_row_is_returned_as_err() {
    use meshuptime_storage::AlertingState;
    let store = MemoryStore::new();
    store.inject_invalid_incident(&contract::incident_id(77).to_string());
    let got = store.incident(contract::incident_id(77)).await.unwrap();
    assert!(matches!(got, Some(Err(_))), "{got:?}");
}
