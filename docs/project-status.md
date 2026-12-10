# Project status

MeshUptime can run from source on a single machine or as a mesh of full nodes.
The [quick start](guide/quick-start.md) starts the server and admin console with Docker Compose.
For versioned images and the Helm chart, use the versions listed in
[GitHub Releases](https://github.com/meshuptime/meshuptime/releases).

- Nodes run HTTP, TCP, DNS, TLS and heartbeat checks. See [monitoring](architecture/monitoring.md)
  for how check assignments and health verdicts work during a network partition.
- Operators can manage incidents, notifications and public status pages through the console or
  [API](../openapi/openapi.json). Pages can serve HTML, JSON, RSS and Atom from each full node.
- The [TypeScript SDK](guide/typescript-sdk.md) and [Terraform/OpenTofu provider](../sdk/terraform/README.md)
  use the same API. See the [Kubernetes guide](guide/kubernetes.md) for installation and recovery.
- To verify a checkout, use the commands in the [developer guide](development.md). For release
  artifacts, each release includes the image digests and the checksum of the packaged chart.
