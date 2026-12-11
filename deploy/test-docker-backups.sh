#!/usr/bin/env bash
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/data" "$tmp/secrets"
touch "$tmp/env"
chmod 600 "$tmp/env"
cat > "$tmp/bin/stat" <<'MOCK'
#!/usr/bin/env bash
case "$2" in '%a') echo 600;; '%u') echo 0;; '%u:%g') echo 65532:65532;; *) exit 1;; esac
MOCK
cat > "$tmp/bin/chown" <<'MOCK'
#!/usr/bin/env bash
exit 0
MOCK
cat > "$tmp/bin/docker" <<'MOCK'
#!/usr/bin/env bash
if [[ $1 == run && ${2:-} == --rm ]]; then
  if [[ $SUPPORT == yes ]]; then echo 'serve [--backup-dir DIR] [--backup-every 1d] [--backup-keep 14]'; else echo 'serve [--http]'; fi
  exit 1
fi
if [[ $1 == run ]]; then printf '%s\n' "$@" > "$DOCKER_CALLS"; touch "$RUN_STATE"; exit; fi
if [[ $1 == container && $2 == inspect ]]; then
  [[ -f $RUN_STATE ]] || exit 1
  echo mock
  exit
fi
exit 0
MOCK
chmod +x "$tmp/bin/"*
export PATH="$tmp/bin:$PATH" ENV_FILE="$tmp/env" DATA_DIR="$tmp/data" SECRETS_DIR="$tmp/secrets"
export BACKUP_CONFIG="$tmp/config" BACKUP_DIR="$tmp/backups" IMAGE=mock DOCKER_CALLS="$tmp/calls" RUN_STATE="$tmp/state"
export SUPPORT=yes
"$repo/deploy/docker-run.sh" > /dev/null
! grep -qx -- '--backup-dir' "$DOCKER_CALLS"
printf 'BACKUP_ENABLED=1\nAGE_RECIPIENT=age1example\n' > "$BACKUP_CONFIG"
rm -f "$RUN_STATE"
"$repo/deploy/docker-run.sh" > /dev/null
grep -qx -- '--backup-dir' "$DOCKER_CALLS"
grep -qx -- "$BACKUP_DIR:/backups" "$DOCKER_CALLS"
[[ -d $BACKUP_DIR ]]
export SUPPORT=no
rm -f "$RUN_STATE"
"$repo/deploy/docker-run.sh" > /dev/null
! grep -qx -- '--backup-dir' "$DOCKER_CALLS"
printf 'BACKUP_ENABLED=1\nBACKUP_ENABLED=0\n' > "$BACKUP_CONFIG"
if "$repo/deploy/docker-run.sh" > /dev/null 2>&1; then echo 'duplicate opt-in was accepted' >&2; exit 1; fi
