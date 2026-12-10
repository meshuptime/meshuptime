# Vendored CRD schemas

`cargo xtask helm test` validates every render with `kubeconform -strict`, without
`-ignore-missing-schemas`. Kubernetes' own kinds come from kubeconform's default schema location;
the three custom resources the chart can render come from here, named by kubeconform's template
`{{ .Group }}/{{ .ResourceKind }}_{{ .ResourceAPIVersion }}.json` (kind lowercased).

Source: the datreeio CRDs-catalog, https://github.com/datreeio/CRDs-catalog, at commit
`b47880ea17febcd167ee477066b2dee882a5c37a` (2026-12-06). Each file is the catalog's file of the same
path at that commit, unmodified:

| File | Source path in the catalog | SHA-256 |
| --- | --- | --- |
| `gateway.networking.k8s.io/httproute_v1.json` | `gateway.networking.k8s.io/httproute_v1.json` | `4a159fa12dae2b2d5fb461449d53689525ea045c65357320d14b31f26721fc65` |
| `cilium.io/ciliumnetworkpolicy_v2.json` | `cilium.io/ciliumnetworkpolicy_v2.json` | `585b8964e637dad0213ad2feb581d6333207c155cdbe394c68b2d1d5defb7833` |
| `monitoring.coreos.com/servicemonitor_v1.json` | `monitoring.coreos.com/servicemonitor_v1.json` | `78062f4c2364bf6056a8df40cfb7039936f836014aff2078c0c598dfce69c51e` |

Raw URL of a file: `https://raw.githubusercontent.com/datreeio/CRDs-catalog/<commit>/<source path>`.

To update, download the three files at a new commit, replace them, and record the commit and
digests here. A schema change that rejects a golden render is a finding, not noise.
