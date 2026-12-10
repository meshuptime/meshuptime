# Security policy

## Reporting a vulnerability

Email [security@meshuptime.dev](mailto:security@meshuptime.dev) to reach the maintainers privately.
Do not post vulnerability details in a public issue, pull request or discussion.

Please include what you found, how to reproduce it, and the impact you expect. We will acknowledge the report, keep you
informed, and credit you in the release notes unless you ask us not to.

## Scope and design

The trust model is documented in `docs/architecture/security-model.md` and ADR-0013. The post-quantum gossip
transport is documented in `docs/architecture/pq-transport.md` and ADR-0016. Reports that the implementation falls
short of either are in scope.

## Supported versions

Fixes land on `main`. Use [GitHub Releases](https://github.com/meshuptime/meshuptime/releases) to find tagged builds.
