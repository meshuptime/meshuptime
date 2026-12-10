# Benchmarks

`meshuptime-bench` measures an orchestrated mesh of real processes. Each node is a `meshuptime serve` supervising its
own post-quantum Corrosion agent: TLS 1.3, X25519MLKEM768 and ML-DSA-65 between agents and between controllers.

```sh
cargo xtask corrosion build-patched
cargo build --release -p meshuptime-server -p meshuptime-bench
./target/release/meshuptime-bench all --label <date>-<where> [--soak-seconds 300]
```

Results go to `results/<label>/`: `results.json` (every number) and `SUMMARY.md` (tables and the environment block).

To run the same workload on Docker, use a locally available node image and two unused consecutive subnets:

```sh
cargo run --release --locked -p meshuptime-bench -- all --label <date>-docker \
  --docker-image meshuptime/node:dev --subnet-octet 195
```

This starts three containers with separate data volumes, stops them after B3 and starts a fresh mesh for B4.
Process RSS and lifetime-average CPU come from `docker top`; database and WAL sizes come from each node's volume.
The run keeps its stopped projects. Results include environment information and are ignored by Git.

## Scenarios

| | What | How |
|---|---|---|
| **B1** | Replication latency | Writes go to node A (`POST /api/v1/monitors`) at 1, 10 and 50 per second. For each write, B and C are polled every 5 ms (`GET /api/v1/monitors/{id}`) from the moment A acknowledges it until they serve it. This is the latency a user of another node experiences: replication plus both APIs. |
| **B2** | Write throughput | 1, 8 and 32 concurrent clients create monitors on A for 15 s each. The current harness includes drain time in the rate; API latency includes reading the response. It counts timeouts (10 s) separately from other failures, and counts potentially committed writes as a subset of those failures. |
| **B3** | Resources | RSS, CPU and DB/WAL sizes per node: empty, during the first B1 and B2 profiles, immediately afterwards and idle after 1,000 more monitors. The current harness samples without stopping the request generators. |
| **B4** | Heartbeat soak | A fresh mesh with 100 ms heartbeats (50 times the default). Samples node A's DB/WAL and RSS approximately every 30 s. Both native and Docker runs read the heartbeat rows, their cr-sqlite clocks, sync gaps and total `crsql_changes` rows through the private agent API. |

## Caveats

- **One machine.** Native nodes share a host and loopback. Docker Desktop nodes share a VM and use a bridge.
  Both compete for CPU. Neither run measures inter-region latency or independent machines.
- **The API is in the loop for B1/B2.** They include HTTP, authentication and validation. Use `corrosion` below
  for the database-only measurement.
- **Only measured numbers are reported.** No extrapolation; the environment block records the hardware, OS,
  toolchain and binary checksums.

## Database, probe and network measurements

```sh
./target/release/meshuptime-bench corrosion --label <date>-native
./target/release/meshuptime-bench probes --label <date>-native
./target/release/meshuptime-bench footprint --label <date>-footprint \
  --docker-image meshuptime/node:dev --subnet-octet 218
./target/release/meshuptime-bench soak --label <date>-bookkeeping \
  --docker-image meshuptime/node:dev --subnet-octet 220 --seconds 1800
./target/release/meshuptime-bench soak --label <date>-native-bookkeeping \
  --meshuptime ./target/release/meshuptime --seconds 1800
```

- **`corrosion`:** a single pinned agent accepts 2,048 unique single-row transactions per concurrency level
  (1, 8, 32), each with a 64-byte value and no retries. The report compares acknowledgements with row counts
  and records errors, timeouts and ambiguous writes. A separate three-agent loopback mesh uses the production
  PQ mutual-TLS policy. It checks identical row values through the two receiving agents at the B1 rates.
- **`probes`:** each profile starts a fresh orchestrated node and a loopback HTTP fixture that holds a request
  for 250 ms. Only that loopback address is allowed for private probes. Once the requested monitors are
  assigned and checks are succeeding, two check intervals are measured. Engine counters report completions
  and outcomes; the receiving fixture independently counts responses and peak simultaneous requests. The
  configured limits are 16 per node and 8 per target. `--meshuptime` can select a specific server binary.
- **`footprint`:** a fresh single-node installation (empty, then 1,000 monitors) is followed by three full replicas, with probes
  disabled. Eight clients create monitors on A. At exactly 0, 1,000 and 10,000 monitors on **every** replica,
  wait 15 s, then measure each process and each database. Linux `eth0` RX/TX byte counters include API
  traffic, replication and background heartbeats; differences between sample points are bridge traffic,
  not WAN bandwidth. Use `--single-node-only` for just the first workload. Docker volumes are retained.
- **`soak`:** run B4 alone. `heartbeat.json` records the environment, binary hashes, timestamps, RSS,
  database/WAL sizes and bookkeeping counts. Each completed sample is also written to stderr so an interrupted
  run can be diagnosed. `elapsed_s` is the start of a sample; its process, storage and SQL reads happen in
sequence. `all --soak-seconds 0` runs only B1–B3.

## Recovery time

Use `d5_d7_partition_heals` and `d3_a_lost_node` in `tests/distributed/tests/mesh.rs` (the `distributed`
feature) to time convergence after a partition and catch-up after a restart. See
[development](../docs/development.md#test-tiers) for the prerequisites.
