#!/usr/bin/env bash
#
# Starts (or replaces) the `keystone` container on the Traefik host. Run as root on the box;
# deploy/redeploy.sh calls it, and an operator can run it by hand. See docs/hosting.md.
#
#   IMAGE=ghcr.io/nrynss/keystone@sha256:<digest> /srv/keystone/deploy/docker-run.sh
#
# Settings (environment, all optional except IMAGE):
#   IMAGE          image to run; pin it by digest            (required)
#   PUBLIC_HOST    the public host name                      (keystone.nryn.dev)
#   EMAIL_FROM     sender for email sign-in, used only when the Resend key file exists
#                                                            (Keystone <sign-in@send.nryn.dev>)
#   CIMD_ORIGINS   space-separated --cimd-origin prefixes    (none: CIMD off, DCR only)
#   DATA_DIR       store directory, mounted at /data         (/srv/keystone/data)
#   ENV_FILE       container environment, mode 0600          (/etc/keystone/env)
#   BACKUP_DIR     host snapshot directory                   (/srv/keystone/backups)
#   BACKUP_CONFIG  opt-in and public recipient               (/etc/keystone/backup.conf)
#   SECRETS_DIR    secret files, each mounted read-only      (/etc/keystone/secrets)
#   MEMORY_LIMIT   memory cap, swap included                 (768m)
#   NAME, NETWORK  container name and Docker network         (keystone, proxy)
#
# Secret files (owned by 65532, mode 0400; the container runs as uid 65532 and reads them):
#   $SECRETS_DIR/github-client-secret  GitHub OAuth app secret -> --github-client-secret-file
#   $SECRETS_DIR/resend-api-key        Resend API key -> KEYSTONE_RESEND_API_KEY_FILE, and turns
#                                      on email sign-in with --email-from "$EMAIL_FROM"
#
# Sign-up is open (owner's decision, #31): no --allow-* flag is passed. To restrict it, set
# KEYSTONE_ALLOW_GITHUB or KEYSTONE_ALLOW_EMAIL in $ENV_FILE.

set -euo pipefail

IMAGE="${IMAGE:?set IMAGE, e.g. ghcr.io/nrynss/keystone@sha256:<digest>}"
PUBLIC_HOST="${PUBLIC_HOST:-keystone.nryn.dev}"
EMAIL_FROM="${EMAIL_FROM:-Keystone <sign-in@send.nryn.dev>}"
CIMD_ORIGINS="${CIMD_ORIGINS:-}"
DATA_DIR="${DATA_DIR:-/srv/keystone/data}"
ENV_FILE="${ENV_FILE:-/etc/keystone/env}"
BACKUP_DIR="${BACKUP_DIR:-/srv/keystone/backups}"
BACKUP_CONFIG="${BACKUP_CONFIG:-/etc/keystone/backup.conf}"
SECRETS_DIR="${SECRETS_DIR:-/etc/keystone/secrets}"
MEMORY_LIMIT="${MEMORY_LIMIT:-768m}"
NAME="${NAME:-keystone}"
NETWORK="${NETWORK:-proxy}"
# Container-side paths.
PORT=7878
SECRETS_MOUNT=/run/secrets

if [[ ! "${PUBLIC_HOST}" =~ ^[a-z0-9.-]+$ ]]; then
  echo "error: PUBLIC_HOST '${PUBLIC_HOST}' is not a lowercase host name" >&2
  exit 1
fi

# The env file: must exist and be private.
if [[ ! -f "${ENV_FILE}" ]]; then
  echo "error: ${ENV_FILE} is missing (template in docs/hosting.md)" >&2
  exit 1
fi
mode="$(stat -c '%a' "${ENV_FILE}")"
case "${mode}" in
  600|400) ;;
  *) echo "error: ${ENV_FILE} is mode ${mode}; want 600 (chmod 600 ${ENV_FILE})" >&2; exit 1 ;;
esac

# Pull before the capability probe, so a rollback can inspect its previous image too.
if [[ "${IMAGE}" == */* ]] && ! docker image inspect "${IMAGE}" >/dev/null 2>&1; then
  docker pull --quiet "${IMAGE}" >/dev/null
fi

usage="$(timeout 10s docker run --rm --network none --read-only --entrypoint /usr/local/bin/keystone "${IMAGE}" serve --help 2>&1 || true)"
image_supports_backup=0
if [[ "${usage}" == *--backup-dir* && "${usage}" == *--backup-every* && "${usage}" == *--backup-keep* ]]; then
  image_supports_backup=1
fi

has_pending_deletion_marker() {
  local deletions_dir="${DATA_DIR}/.deletions" marker student
  [[ -d "${deletions_dir}" && ! -L "${deletions_dir}" ]] || return 1
  for marker in "${deletions_dir}"/*; do
    [[ -e "${marker}" || -L "${marker}" ]] || continue
    student="${marker##*/}"
    if [[ "${student}" =~ ^[a-z0-9][a-z0-9_-]{0,63}$ && -f "${marker}" && ! -L "${marker}" ]]; then
      return 0
    fi
  done
  return 1
}

if (( ! image_supports_backup )) && has_pending_deletion_marker; then
  echo "error: image lacks account-deletion support and ${DATA_DIR}/.deletions contains a pending deletion; deploy a deletion-aware image and let recovery finish before rollback" >&2
  exit 1
fi

backup_enabled=0
if [[ -e "${BACKUP_CONFIG}" || -L "${BACKUP_CONFIG}" ]]; then
  [[ -f "${BACKUP_CONFIG}" && ! -L "${BACKUP_CONFIG}" ]] || { echo "error: backup config must be a regular file" >&2; exit 1; }
  [[ "$(stat -c '%u' "${BACKUP_CONFIG}")" == 0 ]] || { echo "error: backup config must be owned by root" >&2; exit 1; }
  case "$(stat -c '%a' "${BACKUP_CONFIG}")" in 400|600|644) ;; *) echo "error: backup config must not be group or world writable" >&2; exit 1 ;; esac
  enabled_lines=$(grep -c '^BACKUP_ENABLED=' "${BACKUP_CONFIG}" || true)
  [[ "${enabled_lines}" -le 1 ]] || { echo "error: duplicate BACKUP_ENABLED" >&2; exit 1; }
  if grep -q '^BACKUP_DIR=' "${BACKUP_CONFIG}"; then
    echo "error: BACKUP_DIR is fixed at /srv/keystone/backups in the upload service" >&2; exit 1
  fi
  if grep -qx 'BACKUP_ENABLED=1' "${BACKUP_CONFIG}"; then
    if (( image_supports_backup )); then
      backup_enabled=1
      [[ ! -L "${BACKUP_DIR}" ]] || { echo "error: backup directory may not be a symlink" >&2; exit 1; }
      mkdir -p "${BACKUP_DIR}"
      chown 65532:65532 "${BACKUP_DIR}"
      chmod 0700 "${BACKUP_DIR}"
    else
      echo "note: image lacks backup flags; starting it without snapshots" >&2
    fi
  fi
fi

# The data directory: the container runs as uid 65532 and writes its stores here.
mkdir -p "${DATA_DIR}"
if [[ "$(stat -c '%u:%g' "${DATA_DIR}")" != "65532:65532" ]]; then
  echo "Setting ${DATA_DIR} owner to 65532:65532"
  chown -R 65532:65532 "${DATA_DIR}"
fi
chmod 0700 "${DATA_DIR}"

DOCKER_ARGS=(
  --detach
  --name "${NAME}"
  --hostname "${NAME}"
  --restart unless-stopped
  --network "${NETWORK}"
  --memory "${MEMORY_LIMIT}"
  --memory-swap "${MEMORY_LIMIT}"
  # Shutdown checkpoints every open store; each of its stages waits up to 10 s.
  --stop-timeout 30
  --read-only
  --tmpfs /tmp:rw,noexec,nosuid,size=16m
  --cap-drop ALL
  --security-opt no-new-privileges
  -v "${DATA_DIR}:/data"
  --env-file "${ENV_FILE}"
  --label "traefik.enable=true"
  --label "traefik.http.routers.keystone.entrypoints=websecure"
  --label "traefik.http.routers.keystone.rule=Host(\`${PUBLIC_HOST}\`)"
  --label "traefik.http.routers.keystone.tls.certresolver=letsencrypt"
  --label "traefik.http.services.keystone.loadbalancer.server.port=${PORT}"
)

# Public-mode flags, after the image's ENTRYPOINT (serve --http --data /data --addr
# 0.0.0.0:7878 --embedder bge). They replace the image's CMD.
SERVE_ARGS=(
  --public-host "${PUBLIC_HOST}"
  # Behind Cloudflare and Traefik: rate limits key on Cloudflare's client-address header.
  --client-ip-header CF-Connecting-IP
)

if (( backup_enabled )); then
  DOCKER_ARGS+=(-v "${BACKUP_DIR}:/backups")
  SERVE_ARGS+=(--backup-dir /backups --backup-every 1d --backup-keep 14)
fi

github_secret="${SECRETS_DIR}/github-client-secret"
if [[ -f "${github_secret}" ]]; then
  DOCKER_ARGS+=(-v "${github_secret}:${SECRETS_MOUNT}/github-client-secret:ro")
  SERVE_ARGS+=(--github-client-secret-file "${SECRETS_MOUNT}/github-client-secret")
else
  echo "note: ${github_secret} not found; GitHub sign-in is off unless ${ENV_FILE} sets KEYSTONE_GITHUB_CLIENT_SECRET" >&2
fi

resend_key="${SECRETS_DIR}/resend-api-key"
if [[ -f "${resend_key}" ]]; then
  DOCKER_ARGS+=(
    -v "${resend_key}:${SECRETS_MOUNT}/resend-api-key:ro"
    --env "KEYSTONE_RESEND_API_KEY_FILE=${SECRETS_MOUNT}/resend-api-key"
  )
  SERVE_ARGS+=(--email-from "${EMAIL_FROM}")
else
  echo "note: ${resend_key} not found; email sign-in is off" >&2
fi

for origin in ${CIMD_ORIGINS}; do
  SERVE_ARGS+=(--cimd-origin "${origin}")
done

if docker container inspect "${NAME}" >/dev/null 2>&1; then
  echo "Replacing the running ${NAME} container"
  if ! docker stop --time 30 "${NAME}" >/dev/null; then
    echo "error: could not stop ${NAME}; keeping the existing container and aborting replacement" >&2
    exit 1
  fi
  if (( ! image_supports_backup )) && has_pending_deletion_marker; then
    echo "error: a deletion marker appeared while stopping ${NAME}; keeping and restarting the existing deletion-aware container" >&2
    docker start "${NAME}" >/dev/null || echo "error: could not restart ${NAME}; it remains available for manual recovery" >&2
    exit 1
  fi
  docker rm -f "${NAME}" >/dev/null
fi

if (( ! image_supports_backup )) && has_pending_deletion_marker; then
  echo "error: a pending deletion appeared before starting an image without account-deletion support" >&2
  exit 1
fi

echo "Starting ${NAME} from ${IMAGE}"
docker run "${DOCKER_ARGS[@]}" "${IMAGE}" "${SERVE_ARGS[@]}"

echo "Image:        $(docker container inspect "${NAME}" --format '{{.Config.Image}}')"
echo "Memory limit: $(docker container inspect "${NAME}" --format '{{.HostConfig.Memory}}') bytes"
echo "Check health: curl -k -sS --resolve ${PUBLIC_HOST}:443:127.0.0.1 https://${PUBLIC_HOST}/healthz"
