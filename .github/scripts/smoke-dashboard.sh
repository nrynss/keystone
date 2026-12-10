#!/usr/bin/env bash
# Smoke test: runs `keystone serve` on loopback with an empty data directory, requests `/`, and
# fails unless the response is the built dashboard page (web/build/index.html), not the stub
# build.rs embeds when the page was not built.
#
# usage: .github/scripts/smoke-dashboard.sh PATH/TO/keystone [web/build/index.html]
set -euo pipefail

bin=$1
page=${2:-web/build/index.html}
addr=127.0.0.1:${SMOKE_PORT:-18787}

# GNU timeout bounds the server; macOS runners have no `timeout`, so fall back to perl's alarm,
# which survives exec and kills the process with SIGALRM. `exec` turns the backgrounded subshell
# into the bounded process, so `$!` is the process to stop.
bounded() {
  local secs=$1
  shift
  if command -v timeout > /dev/null; then
    exec timeout "$secs" "$@"
  else
    exec perl -e 'alarm shift @ARGV; exec @ARGV or die "exec: $!"' "$secs" "$@"
  fi
}

test -f "$page" || { echo "::error::$page missing: build the page first"; exit 1; }
if curl -fsS --max-time 2 -o /dev/null "http://$addr/" 2> /dev/null; then
  echo "::error::something already answers on http://$addr/; set SMOKE_PORT"
  exit 1
fi
data=$(mktemp -d)
body=$(mktemp)
log=$(mktemp)

bounded 60 "$bin" serve --data "$data" --addr "$addr" 2> "$log" &
server=$!
stop() {
  kill "$server" 2> /dev/null || true
  wait "$server" 2> /dev/null || true
  rm -rf "$data" "$body" "$log"
}
trap stop EXIT

ok=
for _ in $(seq 1 50); do
  if curl -fs --max-time 2 -o "$body" "http://$addr/"; then
    ok=1
    break
  fi
  if ! kill -0 "$server" 2> /dev/null; then
    break
  fi
  sleep 0.2
done
if [ -n "$ok" ] && ! kill -0 "$server" 2> /dev/null; then
  echo "::error::keystone serve exited, yet something answered on http://$addr/"
  ok=
fi
if [ -z "$ok" ]; then
  echo "::error::keystone serve did not answer on http://$addr/"
  cat "$log"
  exit 1
fi

if grep -q 'Keystone dashboard not built' "$body"; then
  echo "::error::/ served the stub page: the binary was built without web/build"
  exit 1
fi
if ! cmp -s "$body" "$page"; then
  echo "::error::/ does not match $page"
  head -c 400 "$body"
  exit 1
fi
echo "smoke ok: http://$addr/ served $page ($(wc -c < "$body") bytes)"
