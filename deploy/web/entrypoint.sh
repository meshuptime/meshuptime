#!/bin/sh
# Chooses how the Caddyfile finds the API, then runs the given command:
#   dns    MU_API_DNS is set: every A/AAAA record of that name, re-resolved every 30 s
#   single MU_API_UPSTREAMS has one entry (the default node:8080): a plain proxy, no health checks
#   multi  two or more entries: active and passive health checks, sticky cookie
# These values are spliced into the Caddyfile, so anything that could change its structure is refused.
set -eu
set -f

nl=$(printf '\n_')
nl=${nl%_}
check() { # check NAME VALUE
	case $2 in
	*'{'* | *'}'* | *'"'* | *"'"* | *'`'* | *'\'* | *"$nl"* | *"$(printf '\r')"*)
		echo "mu-web: $1 must not contain braces, quotes, backslashes or line breaks" >&2
		exit 64
		;;
	esac
}

upstreams=${MU_API_UPSTREAMS:-node:8080}
[ -n "$upstreams" ] || upstreams=node:8080
dns=${MU_API_DNS:-}
port=${MU_API_PORT:-8080}
check MU_API_UPSTREAMS "$upstreams"
check MU_API_DNS "$dns"
check MU_API_PORT "$port"
check MU_PUBLIC_UPSTREAMS "${MU_PUBLIC_UPSTREAMS:-node:8081}"
# An empty trust list is the default. Caddy accepts an empty static source.
# Only CIDR tokens may be substituted into its global servers block.
for cidr in ${MU_GATEWAY_CIDRS:-}; do
	case "$cidr" in
	*[!0-9a-fA-F:./]*|*/*/*|/*|*/) echo 'mu-web: invalid MU_GATEWAY_CIDRS' >&2; exit 64 ;;
	*/*) ;;
	*) echo 'mu-web: MU_GATEWAY_CIDRS needs a prefix length' >&2; exit 64 ;;
	esac
done
# Collapse whitespace after validation: newlines are significant to the Caddyfile.
set_cidrs() { MU_GATEWAY_CIDRS="$*"; }
set_cidrs ${MU_GATEWAY_CIDRS:-}
export MU_GATEWAY_CIDRS
case $port in
*[!0-9]* | '')
	echo "mu-web: MU_API_PORT must be a number" >&2
	exit 64
	;;
esac

if [ -n "$dns" ]; then
	MU_API_MODE=dns
else
	n=0
	# shellcheck disable=SC2034
	for _ in $upstreams; do n=$((n + 1)); done
	if [ "$n" -eq 1 ]; then MU_API_MODE=single; else MU_API_MODE=multi; fi
fi

# The sticky cookie is an HMAC keyed with this; a random one per start unless MU_LB_SECRET is set
# (set it when several web instances must agree). It is never printed.
MU_LB_SECRET=${MU_LB_SECRET:-$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')}
check MU_LB_SECRET "$MU_LB_SECRET"
case $MU_LB_SECRET in
*[[:space:]]*)
	echo "mu-web: MU_LB_SECRET must not contain whitespace" >&2
	exit 64
	;;
esac

export MU_API_UPSTREAMS="$upstreams" MU_API_PORT="$port" MU_API_MODE MU_LB_SECRET
exec "$@"
