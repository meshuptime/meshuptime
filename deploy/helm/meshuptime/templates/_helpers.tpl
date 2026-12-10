{{/* The chart name. */}}
{{- define "meshuptime.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
The fullname <f> every resource is named after. At most 50 characters, so that the longest derived
names (the StatefulSet's revision label <f>-<hash>, <f>-api-headless) stay DNS labels.
*/}}
{{- define "meshuptime.fullname" -}}
{{- $name := "" }}
{{- if .Values.fullnameOverride }}
{{- $name = .Values.fullnameOverride }}
{{- else }}
{{- $chart := default .Chart.Name .Values.nameOverride }}
{{- if contains $chart .Release.Name }}
{{- $name = .Release.Name }}
{{- else }}
{{- $name = printf "%s-%s" .Release.Name $chart }}
{{- end }}
{{- end }}
{{- $name = trimSuffix "-" $name }}
{{- if gt (len $name) 50 }}
{{- fail (printf "the fullname %q is %d characters; at most 50 fit (set fullnameOverride)" $name (len $name)) }}
{{- end }}
{{- $name }}
{{- end }}

{{- define "meshuptime.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "meshuptime.selectorLabels" -}}
app.kubernetes.io/name: {{ include "meshuptime.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "meshuptime.labels" -}}
helm.sh/chart: {{ include "meshuptime.chart" . }}
{{ include "meshuptime.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{/* The mesh component: its pods, and what selects exactly them. */}}
{{- define "meshuptime.mesh.selectorLabels" -}}
{{ include "meshuptime.selectorLabels" . }}
app.kubernetes.io/component: mesh
{{- end }}

{{- define "meshuptime.mesh.labels" -}}
{{ include "meshuptime.labels" . }}
app.kubernetes.io/component: mesh
{{- end }}

{{/* The web component's pods, and the metrics Service's own labels. */}}
{{- define "meshuptime.web.selectorLabels" -}}
{{ include "meshuptime.selectorLabels" . }}
app.kubernetes.io/component: web
{{- end }}

{{- define "meshuptime.web.labels" -}}
{{ include "meshuptime.labels" . }}
app.kubernetes.io/component: web
{{- end }}

{{- define "meshuptime.metrics.selectorLabels" -}}
{{ include "meshuptime.selectorLabels" . }}
app.kubernetes.io/component: metrics
{{- end }}

{{- define "meshuptime.metrics.labels" -}}
{{ include "meshuptime.labels" . }}
app.kubernetes.io/component: metrics
{{- end }}

{{/*
An image's reference from its values {repository, tag, digest}: (list $ image).
repository@digest when a digest is pinned, else repository:tag (the chart's appVersion if empty).
*/}}
{{- define "meshuptime.imageRef" -}}
{{- $ := index . 0 }}
{{- $image := index . 1 }}
{{- if $image.digest }}
{{- printf "%s@%s" $image.repository $image.digest }}
{{- else }}
{{- printf "%s:%s" $image.repository ($image.tag | default $.Chart.AppVersion) }}
{{- end }}
{{- end }}

{{/* The node image. */}}
{{- define "meshuptime.image" -}}
{{- include "meshuptime.imageRef" (list . .Values.image) }}
{{- end }}

{{/* The web component's image. */}}
{{- define "meshuptime.web.image" -}}
{{- include "meshuptime.imageRef" (list . .Values.web.image) }}
{{- end }}

{{/* The DNS name of ordinal i's own Service: (list $ i). */}}
{{- define "meshuptime.podHost" -}}
{{- $ := index . 0 }}
{{- printf "%s-%d.%s.svc.%s" (include "meshuptime.fullname" $) (int (index . 1)) $.Release.Namespace $.Values.clusterDomain }}
{{- end }}

{{/*
The address ordinal i advertises: (list $ i). clusterIP: its own Service's DNS name.
loadBalancer: its own Service's address, mesh.exposure.loadBalancer.ips[i].
*/}}
{{- define "meshuptime.memberHost" -}}
{{- $ := index . 0 }}
{{- $i := int (index . 1) }}
{{- if eq $.Values.mesh.exposure.mode "loadBalancer" }}
{{- index $.Values.mesh.exposure.loadBalancer.ips $i }}
{{- else }}
{{- include "meshuptime.podHost" (list $ $i) }}
{{- end }}
{{- end }}

{{/* host:port, with an IPv6 address in brackets: (list host port). */}}
{{- define "meshuptime.hostPort" -}}
{{- $host := index . 0 }}
{{- if contains ":" $host }}
{{- printf "[%s]:%d" $host (int (index . 1)) }}
{{- else }}
{{- printf "%s:%d" $host (int (index . 1)) }}
{{- end }}
{{- end }}

{{/* A listener on every address of mesh.ipFamily, 0.0.0.0:<port> or [::]:<port>: (list $ port). */}}
{{- define "meshuptime.listen" -}}
{{- $ := index . 0 }}
{{- if eq $.Values.mesh.ipFamily "IPv6" }}
{{- printf "[::]:%d" (int (index . 1)) }}
{{- else }}
{{- printf "0.0.0.0:%d" (int (index . 1)) }}
{{- end }}
{{- end }}

{{/*
The address family of a Service that selects the members: theirs (mesh.ipFamily), single-stack,
so a member's own Service name resolves to exactly one address, in the family it listens in.
*/}}
{{- define "meshuptime.ipFamilies" -}}
ipFamilyPolicy: SingleStack
ipFamilies:
  - {{ .Values.mesh.ipFamily }}
{{- end }}

{{/* Where a Secret's key is mounted: (list "<authority|join|bootstrap|package>" key). */}}
{{- define "meshuptime.secretFile" -}}
{{- printf "/run/secrets/meshuptime/%s/%s" (index . 0) (index . 1) }}
{{- end }}

{{/*
Fails the render unless the values hold together; templates that depend on these call it.
*/}}
{{- define "meshuptime.validate" -}}
{{- $m := .Values.mesh }}
{{- $_ := required "mesh.authority.existingSecret is required: a Secret holding the authority bundle (meshuptime authority create)" $m.authority.existingSecret }}
{{- $_ = required "mesh.joinToken.existingSecret is required: a Secret holding the join token (at least 32 bytes)" $m.joinToken.existingSecret }}
{{- if and (eq $m.bootstrap.mode "join") (not $m.bootstrap.joinPackage.existingSecret) }}
{{- fail "mesh.bootstrap.joinPackage.existingSecret is required when mesh.bootstrap.mode is join: a Secret holding the enrollment package ordinal 0 joins with" }}
{{- end }}
{{- if eq $m.exposure.mode "loadBalancer" }}
{{- $ips := $m.exposure.loadBalancer.ips }}
{{- if lt (len $ips) (int $m.replicas) }}
{{- fail (printf "mesh.exposure.loadBalancer.ips needs one address per member: %d given for mesh.replicas %d" (len $ips) (int $m.replicas)) }}
{{- end }}
{{- range $i, $ip := $ips }}
{{- $norm := lower $ip }}
{{- if or (eq $ip "0.0.0.0") (hasPrefix "127." $ip) (and (contains ":" $norm) (regexMatch "^[0:]*(:0*1)?$" $norm)) (hasPrefix "::ffff:" $norm) }}
{{- fail (printf "mesh.exposure.loadBalancer.ips[%d] must be a routable member address, not %s" $i $ip) }}
{{- end }}
{{- $family := ternary "IPv6" "IPv4" (contains ":" $ip) }}
{{- if ne $family $m.ipFamily }}
{{- fail (printf "mesh.exposure.loadBalancer.ips[%d] %s is %s, but mesh.ipFamily is %s: every member listens and advertises in that one family" $i $ip $family $m.ipFamily) }}
{{- end }}
{{- end }}
{{- if not $m.exposure.loadBalancer.sourceRanges }}
{{- fail "mesh.exposure.loadBalancer.sourceRanges is required in loadBalancer mode: the CIDRs the other clusters' members, and this release's own, reach the members' addresses from. Those addresses publish the enrollment listener (8791), where the join token admits a full member" }}
{{- end }}
{{- end }}
{{- if and $m.passkeys.rpId (not $m.passkeys.origins) }}
{{- fail "mesh.passkeys.origins needs at least one origin when mesh.passkeys.rpId is set" }}
{{- end }}
{{- $web := .Values.web }}
{{- if and $web.enabled (not $web.cookieSecret.existingSecret) }}
{{- fail "web.cookieSecret.existingSecret is required when web.enabled is true: a Secret holding the key of the console's sticky cookie, which every replica must share" }}
{{- end }}
{{- /* Behind the gateway the console answers on each host name, so each is a browser origin a
     passkey ceremony runs at: https://<host>, on any port. Wildcard host names are not checked. */}}
{{- if and $web.enabled .Values.gateway.enabled $m.passkeys.rpId }}
{{- range $host := .Values.gateway.hostnames }}
{{- if not (hasPrefix "*." $host) }}
{{- $listed := false }}
{{- range $origin := $m.passkeys.origins }}
{{- $rest := trimSuffix "/" $origin }}
{{- if or (hasPrefix "https://" $rest) (and (eq $host "localhost") (hasPrefix "http://" $rest)) }}
{{- $rest = trimPrefix "http://" (trimPrefix "https://" $rest) }}
{{- if or (eq $rest $host) (hasPrefix (printf "%s:" $host) $rest) }}
{{- $listed = true }}
{{- end }}
{{- end }}
{{- end }}
{{- if not $listed }}
{{- fail (printf "mesh.passkeys.origins has no https://%s: with web.enabled the console answers on the gateway host name %s, and a passkey ceremony there fails unless its origin is listed" $host $host) }}
{{- end }}
{{- end }}
{{- end }}
{{- end }}
{{- if and .Values.gateway.enabled (eq .Values.gateway.kind "httpRoute") (not .Values.gateway.httpRoute.parentRefs) }}
{{- fail "gateway.httpRoute.parentRefs needs at least one Gateway to attach to when gateway.kind is httpRoute" }}
{{- end }}
{{- if and (eq .Values.networkPolicy.flavor "cilium") (not .Values.networkPolicy.enabled) }}
{{- fail "networkPolicy.flavor is cilium but networkPolicy.enabled is false: enable the policy, or leave the flavor at kubernetes" }}
{{- end }}
{{- if and .Values.metrics.serviceMonitor.enabled (not .Values.metrics.enabled) }}
{{- fail "metrics.serviceMonitor.enabled needs metrics.enabled: the ServiceMonitor scrapes the metrics Service" }}
{{- end }}
{{- end }}

{{/*
A Cilium endpoint selector for a peer chosen by a namespace selector and a pod selector:
(list nsSelector podSelector). Cilium has one flat label space per endpoint, in which a namespace's
labels carry a prefix; both selectors' labels (and expressions) are translated into it.
*/}}
{{- define "meshuptime.cilium.selector" -}}
{{- $labels := dict }}
{{- $exprs := list }}
{{- $parts := list (list "k8s:io.cilium.k8s.namespace.labels." (index . 0)) (list "k8s:" (index . 1)) }}
{{- range $part := $parts }}
{{- $prefix := index $part 0 }}
{{- /* An unset selector adds nothing. */}}
{{- $sel := index $part 1 | default dict }}
{{- range $k, $v := ($sel.matchLabels | default dict) }}
{{- $_ := set $labels (printf "%s%s" $prefix $k) $v }}
{{- end }}
{{- range $e := ($sel.matchExpressions | default list) }}
{{- $exprs = append $exprs (merge (dict "key" (printf "%s%s" $prefix $e.key)) (omit $e "key")) }}
{{- end }}
{{- end }}
{{- $out := dict }}
{{- if $labels }}
{{- $_ := set $out "matchLabels" $labels }}
{{- end }}
{{- if $exprs }}
{{- $_ := set $out "matchExpressions" $exprs }}
{{- end }}
{{- toYaml $out }}
{{- end }}

{{/*
Values parse whole numbers as float64, which TOML would print as 2000.0 (or 2.592e+09): turn
them back into integers, in place, through nested tables and arrays.
*/}}
{{- define "meshuptime.wholeNumbers" -}}
{{- range $k, $v := . }}
{{- if kindIs "float64" $v }}
{{- if eq $v (float64 (int64 $v)) }}
{{- $_ := set $ $k (int64 $v) }}
{{- end }}
{{- else if kindIs "map" $v }}
{{- include "meshuptime.wholeNumbers" $v }}
{{- else if kindIs "slice" $v }}
{{- $items := list }}
{{- range $v }}
{{- if and (kindIs "float64" .) (eq . (float64 (int64 .))) }}
{{- $items = append $items (int64 .) }}
{{- else }}
{{- if kindIs "map" . }}
{{- include "meshuptime.wholeNumbers" . }}
{{- end }}
{{- $items = append $items . }}
{{- end }}
{{- end }}
{{- $_ := set $ $k $items }}
{{- end }}
{{- end }}
{{- end }}

{{/*
The TOML config of ordinal i in a mesh of n members: (list $ i n). mesh.config is merged under the
keys the chart owns, and the chart's keys win.
*/}}
{{- define "meshuptime.nodeToml" -}}
{{- $ := index . 0 }}
{{- $i := int (index . 1) }}
{{- $n := int (index . 2) }}
{{- $m := $.Values.mesh }}
{{- $host := include "meshuptime.memberHost" (list $ $i) }}
{{- $join := eq $m.bootstrap.mode "join" }}

{{- /* Sponsors are this release's other members (in join mode too), at the addresses they
     advertise: their names or, with a LoadBalancer each, their addresses. */}}
{{- $sponsors := list }}
{{- range $j := until $n }}
{{- if ne $j $i }}
{{- $sponsors = append $sponsors (include "meshuptime.hostPort" (list (include "meshuptime.memberHost" (list $ $j)) 8791)) }}
{{- end }}
{{- end }}
{{- /* deadline_ms: give up a minute before the startupProbe would kill the pod. A kill in the
     middle of an admission can leave this node's id enrolled but not recorded locally, and the
     restarted pod is then refused (409 already-enrolled). */}}
{{- $deadline := mul (sub (int $m.startupBudgetSeconds) 60) 1000 }}
{{- $autoJoin := dict "sponsors" $sponsors "may_init" (and (eq $i 0) (not $join)) "deadline_ms" $deadline }}
{{- if and (eq $i 0) $join }}
{{- $_ := set $autoJoin "package_file" (include "meshuptime.secretFile" (list "package" $m.bootstrap.joinPackage.key)) }}
{{- end }}

{{- /* A DNS name is resolved once, at startup, into the gossip address (Corrosion dials by IP);
     an address is the gossip address itself. */}}
{{- $orchestration := dict "advertise_host" $host "auto_join" $autoJoin }}
{{- if ne $m.exposure.mode "loadBalancer" }}
{{- $_ := set $orchestration "gossip_advertise_host" $host }}
{{- end }}
{{- /* Every listener in mesh.ipFamily, the family the member advertises (the server refuses to
     start otherwise). corrosion_api keeps its loopback default, 127.0.0.1:8788. */}}
{{- $_ := set $orchestration "gossip_listen" (include "meshuptime.listen" (list $ 8787)) }}
{{- $_ = set $orchestration "peer_listen" (include "meshuptime.listen" (list $ 8790)) }}
{{- $_ = set $orchestration "enroll_listen" (include "meshuptime.listen" (list $ 8791)) }}
{{- $_ = set $orchestration "authority_bundle_file" (include "meshuptime.secretFile" (list "authority" $m.authority.key)) }}
{{- $_ = set $orchestration "join_token_file" (include "meshuptime.secretFile" (list "join" $m.joinToken.key)) }}
{{- $_ = set $orchestration "verify_endpoint" true }}
{{- if $m.zone }}
{{- $_ = set $orchestration "zone" $m.zone }}
{{- end }}

{{- $http := dict "listen" (include "meshuptime.listen" (list $ 8080)) }}
{{- if $m.trustedProxies }}
{{- $_ = set $http "trusted_proxies" $m.trustedProxies }}
{{- end }}
{{- $auth := dict }}
{{- if $m.bootstrapToken.existingSecret }}
{{- $_ = set $auth "bootstrap_token_file" (include "meshuptime.secretFile" (list "bootstrap" $m.bootstrapToken.key)) }}
{{- end }}
{{- if $m.passkeys.rpId }}
{{- $_ = set $auth "passkeys" (dict "rp_id" $m.passkeys.rpId "rp_name" $m.passkeys.rpName "origins" $m.passkeys.origins) }}
{{- end }}

{{- $owned := dict "orchestration" $orchestration "http" $http }}
{{- $_ = set $owned "node" (dict "name" (printf "%s-%d" (include "meshuptime.fullname" $) $i) "region" $m.region "data_dir" "/var/lib/meshuptime") }}
{{- $_ = set $owned "metrics" (dict "listen" (include "meshuptime.listen" (list $ 9464))) }}
{{- $_ = set $owned "mesh" (dict "mode" "mesh") }}
{{- if $auth }}
{{- $_ = set $owned "auth" $auth }}
{{- end }}

{{- $config := deepCopy ($m.config | default dict) }}
{{- include "meshuptime.wholeNumbers" $config }}
{{- /* mergeOverwrite never overwrites with an empty value (may_init = false, sponsors = []),
     and some owned keys must stay absent: drop the user's copies first. */}}
{{- if kindIs "map" $config.orchestration }}
{{- $_ = unset $config.orchestration "gossip_advertise" }}
{{- $_ = unset $config.orchestration "gossip_advertise_host" }}
{{- if kindIs "map" $config.orchestration.auto_join }}
{{- $_ = unset $config.orchestration.auto_join "sponsors" }}
{{- $_ = unset $config.orchestration.auto_join "may_init" }}
{{- $_ = unset $config.orchestration.auto_join "package_file" }}
{{- end }}
{{- end }}
{{- toToml (mergeOverwrite $config $owned) }}
{{- end }}
