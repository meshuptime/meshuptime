# Backup and recovery

## What a node holds

| Data | Where | Replicated? | Back up? |
|---|---|---|---|
| Control plane: monitors, users, credentials, the mesh registry | Corrosion (`data_dir/corrosion/db/`) | yes, to every full node | one node's backup is enough to reseed a mesh |
| Node identity | `data_dir/node.json` | no | yes, per node (or re-enroll the node as a new one) |
| Node credentials | `data_dir/mesh/tls/` | no (the certificate rows are replicated) | keep the recovery seed's keys protected; re-enroll other lost members |
| The certificate authority | `data_dir/mesh/authority/` on authority nodes | no | **yes**: `meshuptime authority export`, stored offline |
| Managed mesh state (`mesh/state.json`) | per node | no | keep with this member's keys when backing up a recovery seed; it selects the active credential generation and holds the cluster identity and peer hints |

## Backups

- **Corrosion:** `corrosion backup <file>` (the online SQLite backup of a running agent), run with the node's
  generated configuration. Take it from any one full node.
- **The authority:** `meshuptime authority export --out authority.json` after `init`, kept offline like a root
  password. Losing every copy means no new enrollments or renewals. Existing nodes keep running until their
  certificates expire.

For the all-in-one container, run the backup with the same private temporary directory as the supervised agent.
Corrosion loads its SQLite extension there; the container's `/tmp` can be mounted `noexec`.
In this example `/backup` is a **separate writable backup mount** already attached to the node, and the output
file must be new:

```sh
docker exec -e TMPDIR=/var/lib/meshuptime/corrosion/tmp "$node" \
  /usr/local/bin/corrosion -c /var/lib/meshuptime/corrosion/config.toml backup /backup/mesh.snapshot
```

Save the snapshot off the node. For a seed that must start without a surviving peer, also keep a protected,
consistent copy of that member's `node.json`, `mesh/` (including the active credentials and founder markers)
and deployment configuration, plus the offline authority export. Treat these as secrets.

**Restoring the seed:** stop its `meshuptime` process and verify its agent is stopped. Retain the old database
directory for rollback and prepare an empty `corrosion/db/` writable by the node. With its original managed
configuration, identity and keys in place, run the same image against the stopped member's volume:

```sh
docker run --rm --network none --read-only --cap-drop=ALL --volumes-from "$node" \
  -e TMPDIR=/var/lib/meshuptime/corrosion/tmp --entrypoint /usr/local/bin/corrosion "$node_image" \
  -c /var/lib/meshuptime/corrosion/config.toml restore /backup/mesh.snapshot
```

Then start just that seed. Check the cluster ID and a known monitor revision before admitting a fresh member.
Confirm a new write replicates in each direction. A snapshot cannot include later writes or revocations:
reconcile credentials before reopening client traffic. Never start an old copy of a recovered identity alongside it.

## Never

- **Never clone a node's data volume to make another node.** The clone shares the Corrosion actor id, and the two
  diverge silently.
- **Never restore over a running agent.** Stop the node first (`meshuptime` stops its own agent on SIGTERM).
- **Never delete Corrosion's database to fix connectivity.** meshuptime never does. A node that cannot reach its
  peers keeps its data and recovers when they are reachable again.

## Recovery

| Situation | What to do |
|---|---|
| Storage is full | Route writes to another healthy member and free space or expand the volume. Leave `state.db`, its WAL and the node identity in place. A write can return 503; retry with the same idempotency key. The node supervises its agent and resumes writes once space is available. |
| A node's disk is lost | Treat it as a new node: `node enroll` on a member, `join` on the replacement (with `--node-id` to keep the identity). Warm-up (ADR-0014) keeps it unready until it has synced. |
| Every node is lost | Restore one node's data volume from a backup (`corrosion restore` with the agent stopped), restore its `node.json` and `mesh/`, start it, then re-enroll the others as new nodes. |
| The authority's node is lost | `authority import` on another full node from the exported bundle, then restart its `serve`. |
| A node is compromised | `meshuptime node revoke <id>` from another member. If the CA key was on it, replace the CA (see deployment.md). |

## Local telemetry

Raw probe history lives in local SQLite on each node and is not replicated (ADR-0003, ADR-0018).
Back it up per node if its loss matters.
