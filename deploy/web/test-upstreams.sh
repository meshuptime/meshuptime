#!/usr/bin/env bash
# Smoke test for the console's API upstream settings (MU_API_UPSTREAMS, MU_API_DNS, MU_API_PORT).
# Run it against the running compose stack: `deploy/web/test-upstreams.sh`.
#   1. adapts and validates the Caddyfile under each mode's env, and rejects a bad value;
#   2. checks that a lone upstream that is alive but not ready stays reachable (/livez, /readyz);
#   3. recreates only `web` with a live and a dead upstream: 20 requests all succeed, the sticky
#      `mu_lb` cookie is set, the dead upstream fails its active check, and a client pinned to the
#      dead node (forged cookie) fails over;
#   4. restores the default `web` (checked, also when a step above failed).
set -euo pipefail
cd "$(dirname "$0")/../.."

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }

docker compose build web >/dev/null
# The image compose just built, whatever the project is called.
# `config --images web` also lists `node` (web depends on it) in no fixed order, so pick the -web one.
IMAGE=$(docker compose config --images web 2>/dev/null | grep -E -- '-web$' || true)
case "$IMAGE" in
  ''|*$'\n'*) IMAGE=${COMPOSE_PROJECT_NAME:-meshuptime-console}-web ;; # none, or ambiguous
esac

# adapt VAR=value... prints the adapted JSON, and fails if the config does not validate.
adapt() {
  local envs=() kv
  for kv in "$@"; do envs+=(-e "$kv"); done
  docker run --rm "${envs[@]}" "$IMAGE" caddy adapt --config /etc/caddy/Caddyfile --adapter caddyfile --validate \
    2>"$errlog" || { cat "$errlog" >&2; fail "caddy adapt/validate failed for: $*"; }
}

expect() { # expect <label> <json> <pattern>...
  local label=$1 json=$2 pat
  shift 2
  for pat in "$@"; do
    grep -Eq -- "$pat" <<<"$json" || fail "$label: adapted config lacks /$pat/"
  done
  pass "$label validates"
}

refute() { # refute <label> <json> <pattern>
  if grep -Eq -- "$3" <<<"$2"; then fail "$1: adapted config has /$3/"; fi
}

errlog=$(mktemp)
jar=$(mktemp)
SECRET=test-secret-$$
restored=
restore() {
  [ -z "$restored" ] || return 0
  restored=1
  echo "restoring the default web"
  docker compose up -d --no-deps --force-recreate web >/dev/null || { echo "FAIL: recreating default web" >&2; return 1; }
  for _ in $(seq 30); do curl -sf -o /dev/null "$url" && return 0; sleep 1; done
  echo "FAIL: default web not serving after restore" >&2
  return 1
}
cleanup() {
  local rc=$?
  rm -f "$jar" "$errlog"
  if [ -n "${url:-}" ]; then restore || rc=1; fi
  exit "$rc"
}
trap cleanup EXIT

MULTI=('"uri":"/readyz"' '"interval":5000000000' '"fail_duration":30000000000' '"try_duration":5000000000' '"policy":"cookie"' '"name":"mu_lb"')
SINGLE_ABSENT='"uri":"/readyz"|"fail_duration"|"policy":"cookie"|"try_duration"'

single=$(adapt)
expect "default (single node)" "$single" '"dial":"node:8080"'
expect "separate public listener" "$(adapt 'MU_PUBLIC_UPSTREAMS=a.example:8081 b.example:8081')" \
  '"dial":"a.example:8081"' '"dial":"b.example:8081"' '"uri":"/_readyz"'
example=$(docker run --rm -v "$PWD/deploy/web/status-pages.Caddyfile:/etc/caddy/status-pages.Caddyfile:ro" \
  "$IMAGE" caddy adapt --config /etc/caddy/status-pages.Caddyfile --adapter caddyfile --validate)
expect "on-demand certificates" "$example" 'api/v1/public/domains/check' '"on_demand":true'
refute "default (single node)" "$single" "$SINGLE_ABSENT"
lb=$(adapt 'MU_API_UPSTREAMS=https://lb.example')
expect "single load balancer" "$lb" '"dial":"lb.example:443"' '"tls"'
refute "single load balancer" "$lb" "$SINGLE_ABSENT"
expect "two-node list" "$(adapt 'MU_API_UPSTREAMS=a.example:8080 b.example:9090')" "${MULTI[@]}" '"dial":"a.example:8080"' '"dial":"b.example:9090"'
dns=$(adapt MU_API_DNS=api.example.com MU_API_PORT=9000)
expect "DNS name" "$dns" '"policy":"cookie"' '"source":"a"' '"name":"api.example.com"' '"port":"9000"' '"refresh":30000000000' '"unhealthy_status":\[503\]' '"max_fails":3'
refute "DNS name" "$dns" '"dial":"node:8080"'
# An env value that could change the Caddyfile's structure must be refused.
if docker run --rm -e 'MU_API_UPSTREAMS=node:8080 } evil {' "$IMAGE" caddy version >/dev/null 2>"$errlog"; then
  fail "a MU_API_UPSTREAMS value with braces was accepted"
fi
grep -q 'must not contain' "$errlog" || fail "bad value rejected without the expected message"
pass "bad MU_API_UPSTREAMS value rejected"

# A single upstream that is alive but not ready (/readyz 503) must still be proxied, so the console
# keeps its view of the node.
out=$(docker run --rm -i -e MU_API_UPSTREAMS=127.0.0.1:9000 "$IMAGE" sh -s <<'EOF'
printf ':9000 {\n\trespond /livez "alive" 200\n\trespond /readyz "not ready" 503\n\trespond "api-ok" 200\n}\n' > /tmp/up.caddy
XDG_CONFIG_HOME=/tmp/uc XDG_DATA_HOME=/tmp/ud caddy run --config /tmp/up.caddy --adapter caddyfile >/dev/null 2>&1 &
XDG_CONFIG_HOME=/tmp/c XDG_DATA_HOME=/tmp/d caddy run --config /etc/caddy/Caddyfile --adapter caddyfile >/dev/null 2>&1 &
sleep 8
for p in /livez /readyz /api/v1/auth/config; do
  printf '%s ' "$p"; wget -S -O- "http://127.0.0.1:8080$p" 2>&1 | grep -m1 'HTTP/' | tr -d '\r'
done
EOF
)
echo "$out"
grep -q '^/livez .* 200' <<<"$out" || fail "single not-ready upstream: /livez not proxied"
grep -q '^/readyz .* 503' <<<"$out" || fail "single not-ready upstream: /readyz did not reach the node's 503"
grep -q '^/api/v1/auth/config .* 200' <<<"$out" || fail "single not-ready upstream: API not proxied"
pass "a lone not-ready upstream stays reachable"

echo "recreating web with one live and one dead upstream"
MU_LB_SECRET=$SECRET MU_API_UPSTREAMS="node:8080 10.89.0.250:8080" docker compose up -d --no-deps --force-recreate web >/dev/null
url="http://$(docker compose port web 8080)/api/v1/auth/config"
for _ in $(seq 30); do curl -sf -o /dev/null "$url" && break; sleep 1; done

for i in $(seq 20); do
  code=$(curl -s -o /dev/null -w '%{http_code}' -c "$jar" -b "$jar" "$url")
  [ "$code" = 200 ] || fail "request $i returned $code"
done
pass "20/20 requests returned 200 with a dead upstream in the pool"
cookie=$(awk '$6=="mu_lb"{print $7}' "$jar")
[ -n "$cookie" ] || fail "no mu_lb cookie was set"
hmac() { printf '%s' "$1" | openssl dgst -sha256 -hmac "$SECRET" | awk '{print $NF}'; }
live=$(hmac node:8080)
dead=$(hmac 10.89.0.250:8080)
[ "$cookie" = "$live" ] || fail "mu_lb is not the HMAC of the live node's address (got $cookie)"
pass "sticky cookie mu_lb set, keyed (HMAC of node:8080)"

# The active health check runs every 5 s; give it a few cycles.
for _ in $(seq 15); do
  docker compose logs web 2>&1 | grep '10\.89\.0\.250' | grep -q 'health_checker.active.*HTTP request failed' && break
  sleep 1
done
docker compose logs web 2>&1 | grep '10\.89\.0\.250' | grep 'health_checker.active.*HTTP request failed' | tail -n 1 \
  || fail "dead upstream not failing its health check in the web log"
pass "dead upstream failing its active health check (out of the pool)"

# A client pinned to the dead node must fall back to a live one.
for i in 1 2 3 4 5; do
  code=$(curl -s -o /dev/null -w '%{http_code}' -H "Cookie: mu_lb=$dead" "$url")
  [ "$code" = 200 ] || fail "request pinned to the dead node returned $code"
done
pass "clients pinned to the dead node fail over (5/5 returned 200)"

restore || fail "restoring the default web"
curl -sf "$url" >/dev/null || fail "default web not serving after restore"
pass "default web restored"
