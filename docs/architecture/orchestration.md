# Mesh orchestration

One mesh for operators. Run `meshuptime init` once, on the first node. For each later node, create a package on a
member and run `meshuptime join` on the new node. Everything else is reconciled by each node's controller:
- certificates;
- Corrosion configuration and lifecycle;
- bootstrap peers;
- revocation;
- recovery.

Decisions and alternatives are in [ADR-0017](../adr/0017-unified-mesh-orchestration.md).

## Commands

| Command | Where | What it does |
|---|---|---|
| `meshuptime init --config c.toml` | the first node | Creates the mesh: cluster id, ML-DSA-65 CA (this node becomes the authority), node key and certificate. Idempotent. |
| `meshuptime node enroll --name b --out b.package [--role full\|api\|worker] [--ttl-minutes 60] [--node-id <id>]` | any member running `serve` | Writes a one-time package (mode 0600). `--node-id` re-enrolls an existing node, after its certificate expired. |
| `POST /api/v1/mesh/enrollments` | any member, admin | The same, over the API (`mesh:write`, recent session or bootstrap token). The package is shown once. |
| `meshuptime join --package b.package --config c.toml` | the new node | Generates the node's key, enrolls at the first reachable endpoint in the package, and checks the certificate against the package's CA. Idempotent. A package bound to this node's id (`node enroll --node-id`) re-enrolls it when its certificate expired or its credentials were lost, keeping what it learned; otherwise it changes nothing, so `serve --join` is safe on every restart. |
| `meshuptime serve [--init \| --join <package>]` | every node | Runs the server and, with orchestration configured, the node's own Corrosion agent and controller. `--init`/`--join` run that step first when needed (one command for containers). |
| `meshuptime node revoke <node-id> [--reason …]` / `POST /api/v1/mesh/nodes/{id}/revoke` | any member | Permanent. Enforced at once on the peer protocol, and by Corrosion once members install the new CRL. |
| `meshuptime authority export --out f` / `authority import --bundle f` | authority, then another full node | Copies the CA (keep the file like a root password), so the mesh survives losing the first node. |

`init`, `join` and `authority import` rewrite the node's mesh state, so they refuse while `meshuptime serve` runs on
the same data directory (it holds `mesh/serve.lock`): stop it, run the command, start it again.

**What a package is.** A package is a secret: it carries a one-time token and the CA the new node will trust.
Deliver it like a password. It is checksummed, so a truncated or mistyped copy is refused.

## Configuration

```toml
[orchestration]
corrosion_bin = "/usr/local/bin/corrosion"         # the post-quantum build (cargo xtask corrosion build-patched)
schema_dir = "/usr/share/meshuptime/schema"
advertise_host = "10.0.0.5"                        # IP or DNS name peers use to reach this node (required)
# gossip_advertise = "10.0.0.5:8787"               # required when advertise_host is a name: Corrosion dials by IP
peer_listen = "0.0.0.0:8790"                       # peer protocol, mutual TLS
enroll_listen = "0.0.0.0:8791"                     # enrollment, server TLS only; omit to disable on this node
gossip_listen = "0.0.0.0:8787"                     # Corrosion gossip (UDP, QUIC)
corrosion_api = "127.0.0.1:8788"                   # loopback only
# zone = "a"                                       # failure domain inside node.region, for bootstrap diversity
# interval_ms = 15000, isolation_after_ms = 60000, restart_interval_ms = 120000
# cert_validity_ms = 2592000000 (30 days), renew_at_percent = 66, verify_endpoint = true
```

## Ports

| Port | Protocol | Who connects | Authentication |
|---|---|---|---|
| 8787/udp | Corrosion gossip (QUIC) | members' agents | mutual TLS 1.3, X25519MLKEM768, ML-DSA-65, CRL |
| 8790/tcp | peer protocol (HTTPS) | members' controllers | the same, plus the registry: revoked or unenrolled identities are refused; 64 connections, 8 per address, one request each |
| 8791/tcp | enrollment (HTTPS) | joining nodes | server TLS only; one route; rate-limited per address; 8 connections, 2 per address |
| 8788/tcp | Corrosion API | this node's application | loopback, bearer token |
| 8080/tcp | meshuptime API | users | ADR-0015 |

## Files under `node.data_dir`

| Path | What |
|---|---|
| `node.json` | the node's identity (ADR-0007) |
| `verified-sync.actor` | the last local Corrosion database observed to synchronize; a new member stays unready until its own database does so |
| `mesh/state.json` | the local cache: cluster, role, verified peers, bootstrap hints, revocations, the current credential generation |
| `mesh/tls/ca.pem`, `mesh/tls/crl.pem` | the trust bundle and the installed revocation list |
| `mesh/tls/gen-N/node.pem`, `node.key` | one credential generation (the key is mode 0600 and never leaves the node) |
| `mesh/authority/ca.pem`, `ca.key` | authority nodes only |
| `corrosion/config.toml`, `config.last-good.toml` | generated; the last configuration verified healthy |
| `corrosion/db/state.db` | Corrosion's database. Never edited or deleted by meshuptime. |
| `corrosion/corrosion.pid`, `corrosion.log`, `api.token` | supervision |

## Failure behaviour and the tests that show it

`GET /api/v1/system` includes `cluster_id` for an enrolled member and `null` on an unmanaged node.
A spent package on a fresh disk can fall back to a sponsor even when the package named the old member's id.
Only an admission that succeeds persists a proposed id. A configured or persisted identity is never exchanged
for a fresh one; a join token cannot re-key an existing member. Permanent local errors stop before requesting
another package.

| Scenario | Behaviour | Test |
|---|---|---|
| Rust process dies, Corrosion keeps running | The agent keeps replicating. On restart it is adopted (same pid). | `rust_and_corrosion_crashes_recover_without_duplicates_or_data_loss` |
| Corrosion dies, Rust keeps running | Restarted with backoff; nothing written is lost. | same |
| Bootstrap node removed | Others continue. A simultaneous restart recovers from cached peers. | `init_join_relay_replicate_and_survive_losing_the_bootstrap_node` |
| Certificate rotation | New key and certificate at ⅔ of its life; the agent restarts; replication continues. | `certificate_rotation_keeps_replicating` |
| Revoked node rejoins | The CRL refuses it in Corrosion; the peer protocol refuses its identity. | `a_revoked_node_is_cut_off_from_both_meshes` |
| Untrusted CA, classical crypto, no client certificate | Refused at the handshake. | `crates/orchestrator` transport tests, `crates/pqtls` live suite |
| Idle mesh | No restarts and no configuration changes (only the bootstrap list may be rewritten). | `init_join_…` (idempotence check), `reconcile` unit tests |
| Database partitioned, application mesh connected | After a minute isolated: one restart with fresh bootstrap peers, then a rejoin, then backoff. | `reconcile::tests::isolation_restarts_once_then_rejoins_then_backs_off`; the Compose test in M5 |
| Application mesh partitioned, database connected | Peers are marked unreachable; Corrosion is left alone. | `reconcile` (a failed inspection never restarts); the Compose test in M5 |
| Advertised address changes | Configured in `[orchestration]`. On restart the node renews its certificate for the new SANs and publishes the new endpoints. | `renewal` triggers in the controller; the Compose test in M5 |
| Certificate expired | The node is isolated until re-enrolled with a package bound to its id. | `a_package_bound_to_a_joined_node_re_enrolls_it`, `reenrollment_keeps_the_node_id_and_increments_the_generation` |
| A joiner loses the answer after its enrollment committed (the write's outcome was unknown, the authority's storage failed while answering, or the reply never came) | Within the same `join` run, the joiner retries first an endpoint whose answer was unknown: it answered `unavailable`, or took the whole request and never answered. Connect and TLS failures don't count. Meanwhile it holds another endpoint's spent-token refusal for about 30 s, checked between rounds: a round already in progress finishes first. It never holds past the run's retry window, then returns the refusal unchanged. So in join mode, a spent package's fallback to the sponsors may come about 30 s later. The same certificate comes back, never a new one, only from the authority that consumed the token. That is guaranteed on a direct retry. Through a relaying member it happens only when the member forwards to that authority, which is always the case in a mesh with one authority. It must be within 15 minutes of the consumption, and not after that authority restarts. The retry must carry the same token, node id, public key and addresses. The certificate must still be the node's newest, and the node must not be revoked. Limits: the relay itself has no preference for the authority that consumed the token. Another authority, a restart, or a new `join` run (a new key) gets the spent-token refusal. | `a_join_whose_answer_was_lost_after_its_enrollment_committed_succeeds_on_retry`, `a_join_retries_the_authority_whose_answer_was_unknown_when_another_refuses`, `a_join_asks_the_endpoint_whose_answer_was_unknown_before_the_others`, `a_refusal_held_for_an_unknown_answer_is_final_when_the_window_ends`, `a_held_refusal_is_final_after_the_hold_even_in_a_long_window`, `an_endpoint_that_never_completes_tls_is_not_an_unknown_answer`, `after_a_lost_answer_the_token_stays_spent_for_any_other_node_key_or_address` |
| A new configuration fails health or the endpoint gate | The agent is stopped, the last good configuration runs again, and the new one is retried with backoff (1 s doubling to 5 min). | `failed_starts_back_off_before_trying_a_configuration_again` |
| A forged registry row claims a huge revocation-list number | Ignored: lists are ordered by the number signed inside them, and only lists the CA signed count. | `crl_numbers_come_only_from_signed_lists` |
| One host opens many connections | It gets at most its per-address share; the others keep their slots. | `a_listener_closes_connections_over_the_per_address_limit` |

## Acceptance criteria (spec §10)

| # | Criterion | Where |
|---|---|---|
| 1–6 | A initializes; B joins by package; B's Corrosion is provisioned and finds bootstrap peers; C joins through B (relay); all three replicate | `init_join_relay_replicate_and_survive_losing_the_bootstrap_node` |
| 7, 8 | The bootstrap node is removed; recovery from trusted local peer information | same |
| 9 | Rotation preserves replication | `certificate_rotation_keeps_replicating` |
| 10 | Unauthorized peers cannot join either mesh | transport tests (untrusted CA, revoked identity), the pqtls live suite (Corrosion with an untrusted CA), `a_revoked_node_is_cut_off_from_both_meshes` |
| 11 | Classical-only connections are refused | `classical_offer_is_refused`, the pqtls live suite, the endpoint gate on every start |
| 12 | Reconciliation is idempotent and bounded | the idle check above, `reconcile` unit tests |
| 13 | No external coordinator | every test above runs only meshuptime and Corrosion |

## API and worker members

A member enrolled with `--role api` or `--role worker` holds no database replica: it runs the controller (peer
protocol, renewal, revocations) but never a Corrosion agent, so it never joins gossip or bootstrap lists. Its
application uses a full member's Corrosion API, configured as usual:

```toml
[corrosion]
api_url = "http://10.0.0.1:8788"          # a full member's Corrosion API, on a private network only
bearer_token_file = "/run/secrets/corrosion_token"
```

The enrollment role selects the mesh topology; `node.roles` and `monitoring.enabled` select what the local
application runs. For a dedicated API set `node.roles = ["api"]`. For a dedicated probe worker set
`node.roles = ["worker"]` and `monitoring.enabled = true`. Keep its HTTP listener private for management.
The full member must listen for these clients (`orchestration.corrosion_api` on a private address).
`an_api_member_serves_without_running_an_agent` exercises reads and writes through an API replica.
`a_dedicated_worker_runs_checks_without_adding_a_database_replica` checks that a worker's HTTP verdict
reaches the full member while the database membership stays the same.

## Revoking an authority

Revoking a node that has held the CA (it enrolled members or issued revocation lists; `node revoke` warns) cuts its
current certificates off, but it still has the CA key and could sign new ones. Controllers refuse identities the
registry has not enrolled, but Corrosion gossip accepts any certificate the CA signed. Until a CA rotation exists as a
command, the remedy is to re-create the mesh's trust: a new mesh (`init`) that the remaining members join, or
restoring from backup. Keep authority bundles like root passwords and give the authority role to few nodes.

## Limitations (Corrosion v1.0.0)

- Bootstrap peers, addresses and TLS material are read at startup only, so changes restart the agent. The
  controller keeps that to a minimum and rate-limits it.
- Revocation needed patch 0002 (`crl_file`). Without it, a revoked node with a valid certificate could rejoin the
  database mesh until its certificate expires.
- An address change has been seen to freeze the ring upstream (#569). Stable addresses remain the recommendation.
- Enrollment is single-use per authority. Two authorities inside the replication window could each accept the same
  package once. The same joiner asking again for an answer it lost is not a second use. Within the same `join` run,
  it gets the certificate already issued, never a new one, within 15 minutes, and not after the authority that
  consumed the token restarts. That is guaranteed only on a direct retry to that authority. Through a relaying member
  it happens only when the member forwards to that authority, which is always the case in a mesh with one authority
  (see the failure table above).
