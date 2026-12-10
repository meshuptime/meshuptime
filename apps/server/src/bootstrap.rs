//! The bootstrap provisioner (design: first-run setup, § 2): it stores the bootstrap
//! credential that lets an operator create the first administrator.
//!
//! - **A user-defined token** (`auth.bootstrap_token_file`): every node that has the file
//!   inserts the same deterministic row, insert-if-absent. A founder that has not settled
//!   inserts at once; any other node, a settled founder included, only after it synced with a
//!   peer, so a new or wiped database first receives the replicated row, revoked or not, and
//!   never revives a revoked one.
//! - **A generated token**: only the founder, with no file, no user and no bootstrap credential
//!   (live or revoked) once its warm-up has ended, mints one, stores it, and only then logs it,
//!   once. That right is used up once (`mesh/founder.settled`), so a founder whose database
//!   alone is lost never mints a second token into a mesh that is already set up.

use anyhow::{Result, bail};
use meshuptime_application::Clock;
use meshuptime_auth::token;
use meshuptime_config::read_secret_file;
use meshuptime_domain::auth::{CredentialKind, CredentialRecord};
use meshuptime_domain::ids::{ActorId, CredentialId, NodeId, PrincipalId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_orchestrator::state::{MeshPaths, write_atomic};
use meshuptime_storage::{AuthWrite, StorageError, UserRepository};
use secrecy::{ExposeSecret, SecretString};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// The name of the row a user-defined token is stored as, the same on every node.
pub const FILE_TOKEN_NAME: &str = "bootstrap (file)";
/// The name of the founder's generated token.
pub const GENERATED_TOKEN_NAME: &str = "bootstrap (generated)";

/// How often a node that has not synced with a peer yet checks again.
const SYNC_POLL: Duration = Duration::from_secs(1);
/// The first pause after a storage error; it doubles up to [`MAX_RETRY`].
const FIRST_RETRY: Duration = Duration::from_millis(500);
const MAX_RETRY: Duration = Duration::from_secs(30);

/// The token the founder generated, handed to `log` once it is stored.
pub struct GeneratedToken {
    pub credential_id: CredentialId,
    pub token: SecretString,
}

impl std::fmt::Debug for GeneratedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedToken")
            .field("credential_id", &self.credential_id)
            .finish_non_exhaustive()
    }
}

pub struct ProvisionerDeps {
    /// The plaintext of `auth.bootstrap_token_file`, when configured.
    pub file_secret: Option<SecretString>,
    /// This node founded the mesh and has not settled yet ([`FounderStatus`]): only then may it
    /// generate a token, or insert the file's row without waiting for a sync.
    pub may_generate: bool,
    /// Records, durably, that the founder settled; called once, when it first does.
    pub settle: Arc<dyn Fn() + Send + Sync>,
    /// This node has synced with a peer (the mesh runtime's warm-up signal).
    pub synced: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Remember the actual write receipt's database, so an ordinary restart can provision a
    /// changed file even in a mesh of one, without giving a replaced database that privilege.
    pub remember_actor: Arc<dyn Fn(&ActorId) + Send + Sync>,
    /// The mesh runtime's warm-up has ended: it completed, timed out or was not needed.
    pub warmed_up: Arc<dyn Fn() -> bool + Send + Sync>,
    pub store: Arc<dyn UserRepository>,
    pub clock: Arc<dyn Clock>,
    /// Recorded as the generated row's writer.
    pub node_id: NodeId,
    /// Logs a generated token; called once, after the row is stored.
    pub log: Arc<dyn Fn(&GeneratedToken) + Send + Sync>,
}

/// What this node may do as the mesh's founder, from the files under `mesh/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FounderStatus {
    /// `mesh/founder` exists.
    pub is_founder: bool,
    /// The founder has not settled (`mesh/founder.settled` is absent): it may generate a
    /// token, and it inserts the file's row without waiting for a sync.
    pub may_generate: bool,
}

/// Read at startup. A file that cannot be checked is taken the way that forbids generating:
/// the marker as absent, the settlement as present.
pub fn founder_status(paths: &MeshPaths) -> FounderStatus {
    let is_founder = paths.founder_marker().try_exists().unwrap_or(false);
    let settled = paths.founder_settled().try_exists().unwrap_or(true);
    FounderStatus {
        is_founder,
        may_generate: is_founder && !settled,
    }
}

/// Records that the founder settled: its right to generate a token is used up, so losing its
/// database later never mints a second one.
pub fn record_settled(paths: &MeshPaths) -> std::io::Result<()> {
    write_atomic(&paths.founder_settled(), b"settled\n", 0o644)
}

/// Reads `auth.bootstrap_token_file`: at least [`token::BOOTSTRAP_TOKEN_MIN_BYTES`], and not
/// starting with a token prefix (`mub_` and the others): such a bearer is only ever checked as
/// a token of that kind, so the secret could never authenticate.
pub fn read_file_secret(path: &Path) -> Result<SecretString> {
    let secret = read_secret_file(path, token::BOOTSTRAP_TOKEN_MIN_BYTES)?;
    if let Some(kind) = token::token_prefix(secret.expose_secret()) {
        bail!(
            "{}: the bootstrap token starts with `{}_`, the prefix of meshuptime {} tokens, so it \
             is checked as one and could never authenticate; write a random secret instead \
             (for example `openssl rand -hex 32`)",
            path.display(),
            kind.prefix(),
            kind.as_str(),
        );
    }
    Ok(secret)
}

/// The row a user-defined secret is stored as. Every node writes exactly these values for the
/// same key (an exception to the one-writer rule, ADR-0024), so the per-column merge is
/// stable whoever inserted first: the id and hash come from the secret, the time is 0, the
/// node nil and the writer the bootstrap principal.
pub fn file_credential(secret: &str) -> CredentialRecord {
    CredentialRecord {
        credential_id: token::bootstrap_credential_id(secret),
        user_id: None,
        kind: CredentialKind::Bootstrap,
        name: FILE_TOKEN_NAME.to_string(),
        secret_hash: token::hash(secret),
        scopes: Vec::new(),
        created_at: TimestampMs(0),
        expires_at: None,
        revoked_at: None,
        retires: None,
        created_by_node: NodeId::from_uuid(Uuid::nil()),
        created_by: PrincipalId::bootstrap(),
    }
}

/// The production `log`: one INFO line, the token in its own field. Logging a plaintext
/// credential is a deliberate exception (ADR-0024): this token is single-purpose, logged once,
/// and revoked when setup completes in the console.
pub fn log_generated(generated: &GeneratedToken) {
    let credential_id = generated.credential_id;
    tracing::info!(
        bootstrap_token = generated.token.expose_secret(),
        %credential_id,
        "meshuptime setup: bootstrap token generated; open /setup on the console or use it as a bearer token; it is revoked when setup completes in the console; after headless setup, delete it with DELETE /api/v1/tokens/{credential_id}"
    );
}

/// Starts the provisioner in the background; it ends once its row is stored, or at once when
/// there is nothing to do.
///
/// A founder that may still generate settles the first time it stores the file's row,
/// generates and stores a token, or finds a user or any bootstrap row: `settle` then records
/// that its right to generate is used up. A founder that stops before the record is written
/// finds its row at the next start, and settles then.
pub fn spawn_provisioner(deps: ProvisionerDeps) -> JoinHandle<()> {
    tokio::spawn(async move {
        let settled = match &deps.file_secret {
            Some(secret) => provision_file(&deps, secret.expose_secret()).await,
            None if deps.may_generate => generate(&deps).await,
            None => false,
        };
        if settled && deps.may_generate {
            (deps.settle)();
        }
    })
}

/// Polls `ready` until it holds.
async fn wait_until(ready: &(dyn Fn() -> bool + Send + Sync)) {
    while !ready() {
        tokio::time::sleep(SYNC_POLL).await;
    }
}

/// Inserts the file's row if it is absent, whatever the state of a present one. Says once
/// whether the stored row is live (enabled: revoke it once setup is done) or revoked
/// (ignored). True once the row is stored.
async fn provision_file(deps: &ProvisionerDeps, secret: &str) -> bool {
    if !deps.may_generate {
        // A new or wiped database must first receive the replicated row: inserting before the
        // sync could revive a revoked token until its revocation arrives. Only a founder that
        // has not settled has nothing to receive; a settled founder whose database was lost
        // waits like a joiner, and one with no peer to sync with never inserts.
        tracing::debug!("waiting for the sync with a peer before storing the bootstrap token");
        wait_until(deps.synced.as_ref()).await;
    }
    let row = file_credential(secret);
    let id = row.credential_id;
    let insert = [AuthWrite::InsertCredential(row)];
    let storing = "storing the bootstrap token from auth.bootstrap_token_file";
    let Some(receipt) = retrying(storing, || deps.store.apply(&insert)).await else {
        return false;
    };
    if let Some(actor) = &receipt.actor_id {
        (deps.remember_actor)(actor);
    }
    let reading = "reading the stored bootstrap token";
    match retrying(reading, || deps.store.get_credential(id)).await {
        Some(Some(Ok(record))) if record.is_revoked() => tracing::warn!(
            credential_id = %id,
            "the configured bootstrap token was revoked; it is ignored"
        ),
        Some(Some(Ok(_))) => tracing::warn!(
            credential_id = %id,
            "the bootstrap admin token from auth.bootstrap_token_file is enabled; once setup is done, revoke it with DELETE /api/v1/tokens/{id} or on the Tokens page (removing or replacing the file does not revoke it)"
        ),
        Some(Some(Err(invalid))) => tracing::warn!(
            credential_id = %id,
            reason = %invalid.reason,
            "the stored bootstrap token is invalid; it does not authenticate"
        ),
        Some(None) | None => {}
    }
    true
}

/// The founder mints a token when the mesh has no user and no bootstrap credential, live or
/// revoked; it stores the token, and only then logs it. True once it stored one, or found the
/// mesh already has a user or a bootstrap credential.
///
/// It looks only once warm-up has ended (synced or timed out; at once when none is needed):
/// a refounded node whose peers are up but not reached yet then finds their users and tokens
/// instead of minting one. A new mesh loses nothing by it: its founder's database is fresh, so
/// it is not ready before warm-up ends either.
async fn generate(deps: &ProvisionerDeps) -> bool {
    tracing::debug!("waiting for the end of warm-up before looking for users and tokens");
    wait_until(deps.warmed_up.as_ref()).await;
    let Some(users) = retrying("counting users", || deps.store.count_users()).await else {
        return false;
    };
    let listed = "looking for a bootstrap token";
    let Some(existing) = retrying(listed, || {
        deps.store
            .list_credentials(CredentialKind::Bootstrap, None, 1)
    })
    .await
    else {
        return false;
    };
    if users > 0 || !existing.rows.is_empty() {
        return true;
    }
    let credential_id = CredentialId::from_uuid(Uuid::now_v7());
    let issued = token::issue(CredentialKind::Bootstrap, credential_id);
    let insert = [AuthWrite::InsertCredential(CredentialRecord {
        credential_id,
        user_id: None,
        kind: CredentialKind::Bootstrap,
        name: GENERATED_TOKEN_NAME.to_string(),
        secret_hash: issued.hash,
        scopes: Vec::new(),
        created_at: deps.clock.now(),
        expires_at: None,
        revoked_at: None,
        retires: None,
        created_by_node: deps.node_id,
        created_by: PrincipalId::system(),
    })];
    // The same row until it is stored: a write whose outcome was unknown may have stored it,
    // and inserting it again then finds it.
    let storing = "storing the generated bootstrap token";
    let Some(receipt) = retrying(storing, || deps.store.apply(&insert)).await else {
        return false;
    };
    if let Some(actor) = &receipt.actor_id {
        (deps.remember_actor)(actor);
    }
    (deps.log)(&GeneratedToken {
        credential_id,
        token: issued.plaintext,
    });
    true
}

/// Runs `op` until it succeeds, pausing longer after each storage error. `None` when the store
/// refuses the request: that is a bug, and retrying would not help.
async fn retrying<T, F, Fut>(what: &str, mut op: F) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, StorageError>>,
{
    let mut pause = FIRST_RETRY;
    loop {
        match op().await {
            Ok(value) => return Some(value),
            Err(e @ StorageError::Rejected(_)) => {
                tracing::error!(error = %e, "{what} failed; the bootstrap token is not stored");
                return None;
            }
            Err(e) => {
                tracing::warn!(error = %e, retry_in = ?pause, "{what} failed; retrying");
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(MAX_RETRY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use async_trait::async_trait;
    use meshuptime_domain::auth::{PasskeyRecord, UserEvent, UserIdentity, Username};
    use meshuptime_domain::ids::{PasskeyId, UserId};
    use meshuptime_storage::memory::MemoryStore;
    use meshuptime_storage::{AuthWrite, KeysetPage, Loaded, StorageError, WriteReceipt};
    use secrecy::ExposeSecret;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    const T0: i64 = 1_800_000_000_000;
    /// A user-defined secret, as `openssl rand -hex 32` writes it.
    const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const IGNORED: &str = "the configured bootstrap token was revoked; it is ignored";
    const ENABLED: &str = "the bootstrap admin token from auth.bootstrap_token_file is enabled";

    struct FixedClock(i64);

    impl Clock for FixedClock {
        fn now(&self) -> TimestampMs {
            TimestampMs(self.0)
        }
    }

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    /// Everything that happened, in order: the store's writes and the provisioner's logging.
    #[derive(Clone, Default)]
    struct Events(Arc<Mutex<Vec<String>>>);

    impl Events {
        fn push(&self, event: impl Into<String>) {
            self.0.lock().unwrap().push(event.into());
        }

        fn all(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    /// The generated tokens `log` received.
    #[derive(Clone, Default)]
    struct Logged {
        tokens: Arc<Mutex<Vec<(CredentialId, String)>>>,
        events: Events,
    }

    impl Logged {
        fn all(&self) -> Vec<(CredentialId, String)> {
            self.tokens.lock().unwrap().clone()
        }
    }

    fn flag(value: bool) -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(value))
    }

    /// A node's data directory: its `mesh/` files outlive a restart, and its database (the
    /// store) can be lost on its own.
    struct DataDir(tempfile::TempDir);

    impl DataDir {
        /// The node whose `init` created the mesh.
        fn founder() -> DataDir {
            let dir = DataDir(tempfile::tempdir().unwrap());
            write_atomic(&dir.paths().founder_marker(), b"cluster\n", 0o644).unwrap();
            dir
        }

        fn joiner() -> DataDir {
            DataDir(tempfile::tempdir().unwrap())
        }

        fn paths(&self) -> MeshPaths {
            MeshPaths::new(self.0.path())
        }

        fn settled(&self) -> bool {
            self.paths().founder_settled().exists()
        }
    }

    /// The deps `wiring` builds for a node started on `dir`: its founder status read from the
    /// files, and a `settle` that records it there (and as the event `settled`).
    fn deps(
        store: Arc<dyn UserRepository>,
        file: Option<&str>,
        dir: &DataDir,
        synced: &Arc<AtomicBool>,
        logged: &Logged,
    ) -> ProvisionerDeps {
        let synced = synced.clone();
        let paths = dir.paths();
        let status = founder_status(&paths);
        let settled = logged.events.clone();
        let logged = logged.clone();
        ProvisionerDeps {
            file_secret: file.map(|s| SecretString::from(s.to_string())),
            may_generate: status.may_generate,
            settle: Arc::new(move || {
                record_settled(&paths).unwrap();
                settled.push("settled");
            }),
            synced: Arc::new(move || synced.load(Ordering::SeqCst)),
            remember_actor: Arc::new(|_| {}),
            warmed_up: Arc::new(|| true),
            store,
            clock: Arc::new(FixedClock(T0)),
            node_id: node(0xA),
            log: Arc::new(move |g: &GeneratedToken| {
                logged.events.push("logged");
                logged
                    .tokens
                    .lock()
                    .unwrap()
                    .push((g.credential_id, g.token.expose_secret().to_string()));
            }),
        }
    }

    /// Runs a provisioner to its end (a minute of paused time at most).
    async fn run(deps: ProvisionerDeps) {
        tokio::time::timeout(Duration::from_secs(60), spawn_provisioner(deps))
            .await
            .expect("the provisioner did not finish")
            .unwrap();
    }

    async fn bootstrap_rows(store: &dyn UserRepository) -> Vec<CredentialRecord> {
        store
            .list_credentials(CredentialKind::Bootstrap, None, 100)
            .await
            .unwrap()
            .rows
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    async fn revoke(store: &dyn UserRepository, id: CredentialId) {
        store
            .apply(&[AuthWrite::RevokeCredential {
                id,
                at: TimestampMs(T0),
            }])
            .await
            .unwrap();
    }

    /// Log lines written while the guard lives (this thread; tokio tests run their tasks on it).
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }

        fn count(&self, needle: &str) -> usize {
            self.text().matches(needle).count()
        }
    }

    fn capture_json() -> (Captured, tracing::subscriber::DefaultGuard) {
        let captured = Captured::default();
        let sink = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    #[tokio::test(start_paused = true)]
    async fn founder_inserts_file_row_immediately() {
        let store = Arc::new(MemoryStore::new());
        let logged = Logged::default();
        let dir = DataDir::founder();
        // The founder has no peer to sync with: it does not wait for one.
        run(deps(
            store.clone(),
            Some(SECRET),
            &dir,
            &flag(false),
            &logged,
        ))
        .await;
        assert_eq!(bootstrap_rows(&*store).await, vec![file_credential(SECRET)]);
        assert!(logged.all().is_empty(), "a file token is never logged");
        assert_eq!(logged.events.all(), ["settled"]);
        assert!(dir.settled());
    }

    #[tokio::test(start_paused = true)]
    async fn joiner_waits_for_sync_before_inserting() {
        let store = Arc::new(MemoryStore::new());
        let synced = flag(false);
        let logged = Logged::default();
        let dir = DataDir::joiner();
        let task = spawn_provisioner(deps(store.clone(), Some(SECRET), &dir, &synced, &logged));
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(
            bootstrap_rows(&*store).await.is_empty(),
            "inserted before the sync"
        );
        assert!(!task.is_finished(), "gave up waiting for the sync");
        synced.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("not inserted once synced")
            .unwrap();
        assert_eq!(bootstrap_rows(&*store).await, vec![file_credential(SECRET)]);
        assert!(logged.all().is_empty());
        assert!(logged.events.all().is_empty() && !dir.settled());
    }

    #[tokio::test(start_paused = true)]
    async fn file_rows_are_identical_from_any_node() {
        let expected = CredentialRecord {
            credential_id: token::bootstrap_credential_id(SECRET),
            user_id: None,
            kind: CredentialKind::Bootstrap,
            name: "bootstrap (file)".into(),
            secret_hash: token::hash(SECRET),
            scopes: vec![],
            created_at: TimestampMs(0),
            expires_at: None,
            revoked_at: None,
            retires: None,
            created_by_node: NodeId::from_uuid(Uuid::nil()),
            created_by: PrincipalId::bootstrap(),
        };
        let logged = Logged::default();
        // Node A founds the mesh; node B joins a day later. Each has its own id, clock and
        // replica.
        let (dir_a, dir_b) = (DataDir::founder(), DataDir::joiner());
        let at = |store: &Arc<MemoryStore>, dir: &DataDir, id: u128, now_ms: i64| {
            let mut d = deps(store.clone(), Some(SECRET), dir, &flag(true), &logged);
            d.node_id = node(id);
            d.clock = Arc::new(FixedClock(now_ms));
            d
        };
        let (a, b) = (Arc::new(MemoryStore::new()), Arc::new(MemoryStore::new()));
        run(at(&a, &dir_a, 0xA, T0)).await;
        run(at(&b, &dir_b, 0xB, T0 + 86_400_000)).await;
        assert_eq!(bootstrap_rows(&*a).await, vec![expected.clone()]);
        assert_eq!(bootstrap_rows(&*b).await, vec![expected.clone()]);
        // B against A's replica: its insert finds the same row and changes nothing.
        run(at(&a, &dir_b, 0xB, T0 + 86_400_000)).await;
        assert_eq!(bootstrap_rows(&*a).await, vec![expected]);
    }

    #[tokio::test(start_paused = true)]
    async fn provisioner_never_revives_a_revoked_file_token() {
        let (captured, _guard) = capture_json();
        let store = Arc::new(MemoryStore::new());
        let logged = Logged::default();
        let id = token::bootstrap_credential_id(SECRET);
        let (founder, joiner) = (DataDir::founder(), DataDir::joiner());
        run(deps(
            store.clone(),
            Some(SECRET),
            &founder,
            &flag(true),
            &logged,
        ))
        .await;
        assert_eq!(captured.count(IGNORED), 0, "{}", captured.text());
        // A live row: the node warns, once, that the token is enabled and how to revoke it.
        assert_eq!(captured.count(ENABLED), 1, "{}", captured.text());
        assert_eq!(
            captured.count(&format!("DELETE /api/v1/tokens/{id}")),
            1,
            "{}",
            captured.text()
        );
        revoke(&*store, id).await;
        // A restart with the file still mounted: the founder, then a synced joiner. Each
        // logs once that the token is ignored, and neither says it is enabled.
        for (dir, logs) in [(&founder, 1), (&joiner, 2)] {
            run(deps(store.clone(), Some(SECRET), dir, &flag(true), &logged)).await;
            let rows = bootstrap_rows(&*store).await;
            assert_eq!(rows.len(), 1);
            assert!(rows[0].is_revoked(), "revived: {rows:?}");
            assert_eq!(captured.count(IGNORED), logs, "{}", captured.text());
            assert_eq!(captured.count(ENABLED), 1, "{}", captured.text());
        }
        // A revocation that reached a joiner before the row does: the row arrives revoked.
        let fresh = Arc::new(MemoryStore::new());
        revoke(&*fresh, id).await;
        run(deps(
            fresh.clone(),
            Some(SECRET),
            &DataDir::joiner(),
            &flag(true),
            &logged,
        ))
        .await;
        assert!(bootstrap_rows(&*fresh).await[0].is_revoked());
        assert_eq!(captured.count(IGNORED), 3, "{}", captured.text());
        assert_eq!(captured.count(ENABLED), 1, "{}", captured.text());
        assert!(logged.all().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn founder_generates_once_across_restarts() {
        let store = Arc::new(MemoryStore::new());
        let logged = Logged::default();
        let dir = DataDir::founder();
        let founder = || deps(store.clone(), None, &dir, &flag(false), &logged);
        run(founder()).await;
        let tokens = logged.all();
        assert_eq!(tokens.len(), 1, "logged once");
        assert_eq!(logged.events.all(), ["logged", "settled"]);
        assert!(dir.settled());
        let (id, plaintext) = tokens[0].clone();
        assert_eq!(
            token::parse(&plaintext).map(|p| (p.kind, p.credential_id)),
            Some((CredentialKind::Bootstrap, id)),
            "a mub_ token naming its row"
        );
        let rows = bootstrap_rows(&*store).await;
        assert_eq!(
            rows,
            vec![CredentialRecord {
                credential_id: id,
                user_id: None,
                kind: CredentialKind::Bootstrap,
                name: "bootstrap (generated)".into(),
                secret_hash: token::hash(&plaintext),
                scopes: vec![],
                created_at: TimestampMs(T0),
                expires_at: None,
                revoked_at: None,
                retires: None,
                created_by_node: node(0xA),
                created_by: PrincipalId::system(),
            }]
        );
        // Restarts, with the token live and then revoked: nothing is generated or logged.
        run(founder()).await;
        revoke(&*store, id).await;
        run(founder()).await;
        assert_eq!(logged.all().len(), 1);
        assert_eq!(bootstrap_rows(&*store).await.len(), 1);
        assert_eq!(logged.events.all(), ["logged", "settled"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_settled_founder_never_generates_again() {
        let logged = Logged::default();
        let dir = DataDir::founder();
        run(deps(
            Arc::new(MemoryStore::new()),
            None,
            &dir,
            &flag(false),
            &logged,
        ))
        .await;
        assert_eq!(logged.all().len(), 1);
        assert!(dir.settled());
        // Its database alone is lost (the marker stays): the empty replica has no user and no
        // bootstrap row, but a settled founder does not mint a second token.
        let wiped = Arc::new(MemoryStore::new());
        run(deps(wiped.clone(), None, &dir, &flag(false), &logged)).await;
        assert!(bootstrap_rows(&*wiped).await.is_empty());
        assert_eq!(logged.all().len(), 1, "a second token was logged");
        assert_eq!(logged.events.all(), ["logged", "settled"]);
        // A configured file's row waits for a verified sync, as on a joiner: the wiped replica
        // must first receive the replicated row, revoked or not.
        let synced = flag(false);
        let task = spawn_provisioner(deps(wiped.clone(), Some(SECRET), &dir, &synced, &logged));
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(
            bootstrap_rows(&*wiped).await.is_empty(),
            "inserted before the sync"
        );
        assert!(!task.is_finished(), "gave up waiting for the sync");
        synced.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("not inserted once synced")
            .unwrap();
        assert_eq!(bootstrap_rows(&*wiped).await, vec![file_credential(SECRET)]);
        assert_eq!(logged.events.all(), ["logged", "settled"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_settled_founder_whose_sync_never_verifies_stores_no_file_row() {
        let (captured, _guard) = capture_json();
        let store = Arc::new(MemoryStore::new());
        let logged = Logged::default();
        let dir = DataDir::founder();
        // A mesh of one: the founder stores the file's row and settles; the token is revoked.
        run(deps(
            store.clone(),
            Some(SECRET),
            &dir,
            &flag(false),
            &logged,
        ))
        .await;
        assert!(dir.settled());
        revoke(&*store, token::bootstrap_credential_id(SECRET)).await;
        // Its database alone is lost, with the revocation. It has no peer to verify a sync
        // with, so it never stores the row: storing it would revive the revoked token.
        let wiped = Arc::new(MemoryStore::new());
        let task = spawn_provisioner(deps(
            wiped.clone(),
            Some(SECRET),
            &dir,
            &flag(false),
            &logged,
        ));
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(
            bootstrap_rows(&*wiped).await.is_empty(),
            "stored without a verified sync"
        );
        assert!(!task.is_finished(), "gave up waiting for the sync");
        task.abort();
        assert!(logged.all().is_empty());
        assert_eq!(logged.events.all(), ["settled"]);
        assert_eq!(captured.count(IGNORED), 0, "{}", captured.text());
    }

    #[tokio::test(start_paused = true)]
    async fn generation_waits_for_the_end_of_warm_up() {
        let user = UserIdentity {
            user_id: UserId::from_uuid(Uuid::now_v7()),
            username: Some(Username::parse("ada").unwrap()),
            created_at: TimestampMs(T0),
            created_by_node: node(0xB),
            created_by: PrincipalId::cli(),
            created_op: None,
        };
        let peer_token = CredentialRecord {
            name: GENERATED_TOKEN_NAME.into(),
            created_by_node: node(0xB),
            created_by: PrincipalId::system(),
            ..file_credential("a token generated by a founder before this one's volume was lost")
        };
        // A founder that may generate whose peers are up but not reached yet: while its
        // warm-up runs it neither generates nor settles. When warm-up ends it looks again,
        // and finds what replicated meanwhile: a user, a bootstrap row, or nothing.
        let arrivals = [
            Some(AuthWrite::InsertUser(user)),
            Some(AuthWrite::InsertCredential(peer_token)),
            None,
        ];
        for arrival in arrivals {
            let store = Arc::new(MemoryStore::new());
            let logged = Logged::default();
            let dir = DataDir::founder();
            let warmed_up = flag(false);
            let mut d = deps(store.clone(), None, &dir, &flag(false), &logged);
            d.warmed_up = {
                let warmed_up = warmed_up.clone();
                Arc::new(move || warmed_up.load(Ordering::SeqCst))
            };
            let task = spawn_provisioner(d);
            tokio::time::sleep(Duration::from_secs(600)).await;
            assert!(logged.events.all().is_empty(), "{:?}", logged.events.all());
            assert!(!dir.settled());
            assert!(!task.is_finished(), "gave up waiting for warm-up");
            let generates = arrival.is_none();
            if let Some(write) = arrival {
                store.apply(&[write]).await.unwrap();
            }
            let before = bootstrap_rows(&*store).await;
            warmed_up.store(true, Ordering::SeqCst);
            tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .expect("did not finish once warm-up ended")
                .unwrap();
            assert!(dir.settled());
            if generates {
                assert_eq!(logged.events.all(), ["logged", "settled"]);
                assert_eq!(bootstrap_rows(&*store).await.len(), 1);
            } else {
                assert_eq!(logged.events.all(), ["settled"]);
                assert_eq!(bootstrap_rows(&*store).await, before);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn founder_records_settled_when_it_finds_users_or_a_file_row() {
        // A user exists (a mesh set up with the CLI, or founded before first-run setup).
        let logged = Logged::default();
        let users = Arc::new(MemoryStore::new());
        users
            .apply(&[AuthWrite::InsertUser(UserIdentity {
                user_id: UserId::from_uuid(Uuid::now_v7()),
                username: Some(Username::parse("ada").unwrap()),
                created_at: TimestampMs(T0),
                created_by_node: node(0xA),
                created_by: PrincipalId::cli(),
                created_op: None,
            })])
            .await
            .unwrap();
        let dir = DataDir::founder();
        run(deps(users, None, &dir, &flag(false), &logged)).await;
        assert!(dir.settled());
        assert_eq!(logged.events.all(), ["settled"]);
        // The file's row, stored by this founder with the file configured.
        let logged = Logged::default();
        let store = Arc::new(MemoryStore::new());
        let dir = DataDir::founder();
        run(deps(
            store.clone(),
            Some(SECRET),
            &dir,
            &flag(false),
            &logged,
        ))
        .await;
        assert!(dir.settled());
        // Or found by a founder whose file was removed since: no token is generated.
        let logged = Logged::default();
        let dir = DataDir::founder();
        run(deps(store.clone(), None, &dir, &flag(false), &logged)).await;
        assert!(dir.settled());
        assert_eq!(logged.events.all(), ["settled"]);
        assert_eq!(bootstrap_rows(&*store).await, vec![file_credential(SECRET)]);
        // Never a joiner, which has no founder's right to give up.
        let logged = Logged::default();
        let dir = DataDir::joiner();
        run(deps(
            store.clone(),
            Some(SECRET),
            &dir,
            &flag(true),
            &logged,
        ))
        .await;
        assert!(!dir.settled());
        assert!(logged.events.all().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_founder_that_stops_before_recording_settled_settles_on_the_next_start() {
        let store = Arc::new(MemoryStore::new());
        let logged = Logged::default();
        let dir = DataDir::founder();
        // The first start stores and logs its token, then stops before the record is written.
        let mut first = deps(store.clone(), None, &dir, &flag(false), &logged);
        first.settle = Arc::new(|| {});
        run(first).await;
        assert_eq!(logged.all().len(), 1);
        assert!(!dir.settled());
        // The next start finds the token: it records settled, and generates nothing.
        run(deps(store.clone(), None, &dir, &flag(false), &logged)).await;
        assert!(dir.settled());
        assert_eq!(logged.events.all(), ["logged", "settled"]);
        assert_eq!(logged.all().len(), 1);
        assert_eq!(bootstrap_rows(&*store).await.len(), 1);
    }

    #[test]
    fn founder_status_follows_the_marker_and_its_settlement() {
        let dir = DataDir::joiner();
        let paths = dir.paths();
        let status = |is_founder, may_generate| FounderStatus {
            is_founder,
            may_generate,
        };
        assert_eq!(founder_status(&paths), status(false, false));
        write_atomic(&paths.founder_marker(), b"cluster\n", 0o644).unwrap();
        assert_eq!(founder_status(&paths), status(true, true));
        record_settled(&paths).unwrap();
        assert_eq!(
            paths.founder_settled(),
            dir.0.path().join("mesh/founder.settled")
        );
        assert!(paths.founder_settled().exists());
        assert_eq!(founder_status(&paths), status(true, false));
        // Settling is idempotent.
        record_settled(&paths).unwrap();
        assert_eq!(founder_status(&paths), status(true, false));
    }

    #[tokio::test(start_paused = true)]
    async fn no_generation_when_file_configured_or_user_exists_or_not_founder() {
        let logged = Logged::default();
        // The founder with a file: only the file's row.
        let store = Arc::new(MemoryStore::new());
        run(deps(
            store.clone(),
            Some(SECRET),
            &DataDir::founder(),
            &flag(true),
            &logged,
        ))
        .await;
        assert_eq!(bootstrap_rows(&*store).await, vec![file_credential(SECRET)]);
        // The founder when a user exists (a mesh set up with the CLI, or founded before
        // first-run setup).
        let store = Arc::new(MemoryStore::new());
        store
            .apply(&[AuthWrite::InsertUser(UserIdentity {
                user_id: UserId::from_uuid(Uuid::now_v7()),
                username: Some(Username::parse("ada").unwrap()),
                created_at: TimestampMs(T0),
                created_by_node: node(0xA),
                created_by: PrincipalId::cli(),
                created_op: None,
            })])
            .await
            .unwrap();
        run(deps(
            store.clone(),
            None,
            &DataDir::founder(),
            &flag(true),
            &logged,
        ))
        .await;
        assert!(bootstrap_rows(&*store).await.is_empty());
        // Any other node, synced or not.
        for synced in [false, true] {
            let store = Arc::new(MemoryStore::new());
            run(deps(
                store.clone(),
                None,
                &DataDir::joiner(),
                &flag(synced),
                &logged,
            ))
            .await;
            assert!(bootstrap_rows(&*store).await.is_empty());
        }
        assert!(logged.all().is_empty());
    }

    /// The memory store, except that its first `apply` fails: with nothing written (an
    /// outage), or written but reported unknown. Every `apply` outcome is recorded.
    struct FlakyStore {
        inner: MemoryStore,
        failure: Mutex<Option<(StorageError, bool)>>,
        applies: AtomicUsize,
        events: Events,
    }

    #[async_trait]
    impl UserRepository for FlakyStore {
        async fn apply(&self, writes: &[AuthWrite]) -> Result<WriteReceipt, StorageError> {
            self.applies.fetch_add(1, Ordering::SeqCst);
            let failure = self.failure.lock().unwrap().take();
            match failure {
                Some((error, written)) => {
                    if written {
                        self.inner.apply(writes).await?;
                    }
                    self.events.push("apply failed");
                    Err(error)
                }
                None => {
                    let receipt = self.inner.apply(writes).await;
                    self.events.push(if receipt.is_ok() {
                        "apply ok"
                    } else {
                        "apply failed"
                    });
                    receipt
                }
            }
        }
        async fn get_user(&self, id: UserId) -> Result<Option<Loaded<UserIdentity>>, StorageError> {
            self.inner.get_user(id).await
        }
        async fn users_by_username(
            &self,
            username: &Username,
        ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
            self.inner.users_by_username(username).await
        }
        async fn users_by_ids(
            &self,
            ids: &[UserId],
        ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
            self.inner.users_by_ids(ids).await
        }
        async fn list_users(
            &self,
            after: Option<String>,
            limit: u32,
        ) -> Result<KeysetPage<UserIdentity, String>, StorageError> {
            self.inner.list_users(after, limit).await
        }
        async fn count_users(&self) -> Result<u64, StorageError> {
            self.inner.count_users().await
        }
        async fn user_events(
            &self,
            users: &[UserId],
        ) -> Result<Vec<Loaded<UserEvent>>, StorageError> {
            self.inner.user_events(users).await
        }
        async fn get_credential(
            &self,
            id: CredentialId,
        ) -> Result<Option<Loaded<CredentialRecord>>, StorageError> {
            self.inner.get_credential(id).await
        }
        async fn credentials_by_ids(
            &self,
            ids: &[CredentialId],
        ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
            self.inner.credentials_by_ids(ids).await
        }
        async fn credentials_for_user(
            &self,
            user: UserId,
            kind: CredentialKind,
        ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
            self.inner.credentials_for_user(user, kind).await
        }
        async fn list_credentials(
            &self,
            kind: CredentialKind,
            after: Option<String>,
            limit: u32,
        ) -> Result<KeysetPage<CredentialRecord, String>, StorageError> {
            self.inner.list_credentials(kind, after, limit).await
        }
        async fn expired_credentials(
            &self,
            before: TimestampMs,
            limit: u32,
        ) -> Result<Vec<CredentialId>, StorageError> {
            self.inner.expired_credentials(before, limit).await
        }
        async fn get_passkey(
            &self,
            id: PasskeyId,
        ) -> Result<Option<Loaded<PasskeyRecord>>, StorageError> {
            self.inner.get_passkey(id).await
        }
        async fn passkeys_by_ids(
            &self,
            ids: &[PasskeyId],
        ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
            self.inner.passkeys_by_ids(ids).await
        }
        async fn passkeys_for_user(
            &self,
            user: UserId,
        ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
            self.inner.passkeys_for_user(user).await
        }
        async fn passkeys_by_credential(
            &self,
            credential_id: &str,
        ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
            self.inner.passkeys_by_credential(credential_id).await
        }
        async fn any_passkey(&self) -> Result<bool, StorageError> {
            self.inner.any_passkey().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn generated_token_is_logged_only_after_insert() {
        for (error, written) in [
            (StorageError::Unavailable("down".into()), false),
            (StorageError::AmbiguousWrite("timed out".into()), true),
        ] {
            let logged = Logged::default();
            let store = Arc::new(FlakyStore {
                inner: MemoryStore::new(),
                failure: Mutex::new(Some((error.clone(), written))),
                applies: AtomicUsize::new(0),
                events: logged.events.clone(),
            });
            run(deps(
                store.clone(),
                None,
                &DataDir::founder(),
                &flag(false),
                &logged,
            ))
            .await;
            assert_eq!(
                logged.events.all(),
                ["apply failed", "apply ok", "logged", "settled"],
                "{error}"
            );
            assert_eq!(store.applies.load(Ordering::SeqCst), 2);
            // What was logged is what was stored: the retry stored the same token.
            let tokens = logged.all();
            let rows = bootstrap_rows(&*store).await;
            assert_eq!((tokens.len(), rows.len()), (1, 1), "{error}");
            assert_eq!(rows[0].credential_id, tokens[0].0);
            assert!(token::matches(&tokens[0].1, &rows[0].secret_hash));
        }
    }

    #[tokio::test]
    async fn generated_token_log_line_has_the_documented_text_and_fields() {
        let (captured, _guard) = capture_json();
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Bootstrap, id);
        let plaintext = issued.plaintext.expose_secret().to_string();
        log_generated(&GeneratedToken {
            credential_id: id,
            token: issued.plaintext,
        });
        let text = captured.text();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "{text}");
        let line = &lines[0];
        assert_eq!(line["level"], "INFO");
        assert_eq!(
            line["fields"]["message"],
            format!(
                "meshuptime setup: bootstrap token generated; open /setup on the console or use \
                 it as a bearer token; it is revoked when setup completes in the console; after \
                 headless setup, delete it with DELETE /api/v1/tokens/{id}"
            )
        );
        assert_eq!(line["fields"]["bootstrap_token"], plaintext.as_str());
        assert_eq!(line["fields"]["credential_id"], id.to_string());
    }

    #[test]
    fn file_secrets_with_a_token_prefix_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        // A secret that starts like a token is read as a token of that kind, never looked up
        // as a user-defined one: it could never authenticate, so startup stops.
        for kind in CredentialKind::ALL {
            let path = dir.path().join(format!("{}.token", kind.as_str()));
            std::fs::write(&path, format!("{}_{}\n", kind.prefix(), "x".repeat(40))).unwrap();
            let error = format!("{:#}", read_file_secret(&path).unwrap_err());
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(
                error.contains(&format!("starts with `{}_`", kind.prefix())),
                "{error}"
            );
        }
        let path = dir.path().join("ok.token");
        std::fs::write(&path, format!("{SECRET}\n")).unwrap();
        assert_eq!(read_file_secret(&path).unwrap().expose_secret(), SECRET);
        let path = dir.path().join("short.token");
        std::fs::write(&path, "too-short\n").unwrap();
        let error = format!("{:#}", read_file_secret(&path).unwrap_err());
        assert!(
            error.contains(&path.display().to_string()) && error.contains("at least 32"),
            "{error}"
        );
    }
}
