#!/usr/bin/env bash
#
# Deploys one image by digest, checks it through the origin, and rolls back on failure. Run as
# root on the box; .github/workflows/deploy.yml calls it over SSH. See docs/hosting.md.
#
#   /srv/keystone/deploy/redeploy.sh sha256:<digest>
#   /srv/keystone/deploy/redeploy.sh ghcr.io/nrynss/keystone@sha256:<digest>
#
# 1. Records the running image, for rollback.
# 2. Pulls the target and reads the commit it was built from (its
#    org.opencontainers.image.revision label).
# 3. Replaces the container with docker-run.sh (same directory).
# 4. Polls https://$PUBLIC_HOST/healthz through Traefik on this box (curl --resolve to
#    127.0.0.1, because Cloudflare challenges requests from the box's own IP) until it reports
#    that commit. On failure, runs the previous image again and exits 1.
# 5. Removes Keystone images other than the running one and the previous one, and dangling
#    images. Other apps' images are left alone.

set -euo pipefail

REPO="${REPO:-ghcr.io/nrynss/keystone}"
PUBLIC_HOST="${PUBLIC_HOST:-keystone.nryn.dev}"
NAME="${NAME:-keystone}"
HEALTH_TIMEOUT="${HEALTH_TIMEOUT:-60}"
SOURCE_LABEL="org.opencontainers.image.source=https://github.com/nrynss/keystone"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUN="${HERE}/docker-run.sh"

target="${1:?usage: redeploy.sh sha256:<digest> | ${REPO}@sha256:<digest>}"
case "${target}" in
  sha256:*) target="${REPO}@${target}" ;;
esac
if [[ ! "${target}" =~ ^[a-z0-9./-]+@sha256:[0-9a-f]{64}$ ]]; then
  echo "error: '${target}' is not an image pinned by digest (<repo>@sha256:<64 hex>)" >&2
  exit 1
fi
export PUBLIC_HOST NAME

echo "=== Keystone redeploy: ${target} ==="

# 1. Rollback target.
prev_id="$(docker container inspect "${NAME}" --format '{{.Image}}' 2>/dev/null || true)"
prev_ref=""
if [[ -n "${prev_id}" ]]; then
  prev_ref="$(docker image inspect "${prev_id}" --format '{{if .RepoDigests}}{{index .RepoDigests 0}}{{end}}' 2>/dev/null || true)"
  prev_ref="${prev_ref:-${prev_id}}"
  echo "Running now: ${prev_ref}"
else
  echo "No ${NAME} container yet: nothing to roll back to"
fi

# 2. Pull, and read the commit to expect.
docker pull --quiet "${target}" >/dev/null
expected="$(docker image inspect "${target}" --format '{{index .Config.Labels "org.opencontainers.image.revision"}}')"
if [[ ! "${expected}" =~ ^[0-9a-f]{40}$ ]]; then
  echo "error: ${target} has no commit in its org.opencontainers.image.revision label ('${expected}')" >&2
  exit 1
fi
echo "Expected commit: ${expected}"

rollback() {
  echo "error: $1" >&2
  echo "--- last container logs ---" >&2
  docker logs --tail 40 "${NAME}" >&2 2>&1 || true
  if [[ -n "${prev_ref}" ]]; then
    echo "Rolling back to ${prev_ref}" >&2
    IMAGE="${prev_ref}" "${RUN}" >&2 || echo "CRITICAL: rollback to ${prev_ref} failed" >&2
  else
    echo "First deploy: removing the failed container" >&2
    docker rm -f "${NAME}" >/dev/null 2>&1 || true
  fi
  exit 1
}

# 3. Replace the container.
IMAGE="${target}" "${RUN}" || rollback "docker-run.sh failed for ${target}"

# 4. Health through the origin. -k: Traefik's certificate is for Cloudflare, not for curl.
echo "Polling https://${PUBLIC_HOST}/healthz via 127.0.0.1 (up to ${HEALTH_TIMEOUT}s)"
body=""
deadline=$(( $(date +%s) + HEALTH_TIMEOUT ))
while (( $(date +%s) < deadline )); do
  body="$(curl -k -sS --max-time 3 --resolve "${PUBLIC_HOST}:443:127.0.0.1" \
    "https://${PUBLIC_HOST}/healthz" 2>/dev/null || true)"
  if [[ "${body}" == *'"status":"ok"'* && "${body}" == *"\"commit\":\"${expected}\""* ]]; then
    break
  fi
  if [[ "$(docker container inspect "${NAME}" --format '{{.State.Running}}' 2>/dev/null)" != "true" ]]; then
    rollback "the container stopped"
  fi
  body=""
  sleep 2
done
[[ -n "${body}" ]] || rollback "/healthz did not report commit ${expected} within ${HEALTH_TIMEOUT}s"
echo "healthz: ${body}"

# 5. Prune: keep the running image and the previous one (for a quick rollback).
keep="$(docker container inspect "${NAME}" --format '{{.Image}}') ${prev_id}"
while read -r id; do
  [[ -z "${id}" || " ${keep} " == *" ${id}"* || " ${keep} " == *":${id}"* ]] && continue
  docker image rm "${id}" >/dev/null 2>&1 && echo "Removed old image ${id}" || true
done < <(docker image ls --filter "label=${SOURCE_LABEL}" --format '{{.ID}}' | sort -u)
docker image prune -f >/dev/null || true

echo
echo "=== Deployment Successful ==="
echo "Container: ${NAME} ($(docker container inspect "${NAME}" --format '{{.Id}}' | cut -c1-12))"
echo "Image:     ${target}"
echo "Commit:    ${expected}"
echo "Memory:    $(docker stats --no-stream --format '{{.MemUsage}}' "${NAME}")"
