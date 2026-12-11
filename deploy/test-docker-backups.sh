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
if [[ $1 == stop ]]; then
  [[ ${STOP_FAIL:-0} == 1 ]] && exit 1
  touch "$STOP_STATE"
  if [[ ${MARKER_ON_STOP:-0} == 1 ]]; then mkdir -p "$DATA_DIR/.deletions"; touch "$DATA_DIR/.deletions/gh-42"; fi
  exit
fi
if [[ $1 == start ]]; then touch "$START_STATE"; exit; fi
if [[ $1 == rm ]]; then touch "$REMOVE_STATE"; rm -f "$RUN_STATE"; exit; fi
if [[ $1 == run ]]; then printf '%s\n' "$@" > "$DOCKER_CALLS"; touch "$RUN_STATE"; exit; fi
if [[ $1 == container && $2 == inspect ]]; then
  [[ -f $RUN_STATE ]] || exit 1
  echo mock
  exit
fi
exit 0
MOCK
chmod +x "$tmp/bin/"*
assert_present() {
  local pattern=$1 file=$2
  if grep -qx -- "$pattern" "$file"; then return 0; else
    local status=$?
    echo "expected '$pattern' in $file (grep status $status)" >&2
    exit 1
  fi
}
assert_absent() {
  local pattern=$1 file=$2 status
  if grep -qx -- "$pattern" "$file"; then
    echo "unexpected '$pattern' in $file" >&2
    exit 1
  else
    status=$?
    [[ $status == 1 ]] || { echo "grep failed with status $status for $file" >&2; exit "$status"; }
  fi
}
export PATH="$tmp/bin:$PATH" ENV_FILE="$tmp/env" DATA_DIR="$tmp/data" SECRETS_DIR="$tmp/secrets"
export BACKUP_CONFIG="$tmp/config" BACKUP_DIR="$tmp/backups" IMAGE=mock DOCKER_CALLS="$tmp/calls" RUN_STATE="$tmp/state" STOP_STATE="$tmp/stopped" START_STATE="$tmp/started" REMOVE_STATE="$tmp/removed" MARKER_ON_STOP=0 STOP_FAIL=0
export SUPPORT=yes
"$repo/deploy/docker-run.sh" > /dev/null
assert_absent '--backup-dir' "$DOCKER_CALLS"
printf 'BACKUP_ENABLED=1\nAGE_RECIPIENT=age1example\n' > "$BACKUP_CONFIG"
rm -f "$RUN_STATE"
"$repo/deploy/docker-run.sh" > /dev/null
assert_present '--backup-dir' "$DOCKER_CALLS"
assert_present "$BACKUP_DIR:/backups" "$DOCKER_CALLS"
[[ -d $BACKUP_DIR ]]
export SUPPORT=no
rm -f "$RUN_STATE"
"$repo/deploy/docker-run.sh" > /dev/null
assert_absent '--backup-dir' "$DOCKER_CALLS"
mkdir -p "$DATA_DIR/.deletions"
touch "$DATA_DIR/.deletions/gh-42" "$RUN_STATE"
rm -f "$STOP_STATE"
if "$repo/deploy/docker-run.sh" >"$tmp/rollback.log" 2>&1; then
  echo 'unsupported image started with a pending account deletion' >&2
  exit 1
fi
grep -q 'contains a pending deletion' "$tmp/rollback.log"
[[ ! -e $STOP_STATE ]] || { echo 'active container was stopped before pending deletion guard' >&2; exit 1; }
rm "$DATA_DIR/.deletions/gh-42"
printf 'BACKUP_ENABLED=0\nAGE_RECIPIENT=age1example\n' > "$BACKUP_CONFIG"
touch "$DATA_DIR/.deletions/gh-42"
rm -f "$STOP_STATE"
if "$repo/deploy/docker-run.sh" >"$tmp/disabled-marker.log" 2>&1; then
  echo 'disabled backup config bypassed pending deletion guard' >&2
  exit 1
fi
grep -q 'contains a pending deletion' "$tmp/disabled-marker.log"
[[ ! -e $STOP_STATE ]] || { echo 'disabled-config guard stopped active container' >&2; exit 1; }
rm "$DATA_DIR/.deletions/gh-42"
rm -f "$BACKUP_CONFIG"
touch "$DATA_DIR/.deletions/gh-42"
rm -f "$STOP_STATE"
if "$repo/deploy/docker-run.sh" >"$tmp/no-config-marker.log" 2>&1; then
  echo 'missing backup config bypassed pending deletion guard' >&2
  exit 1
fi
grep -q 'contains a pending deletion' "$tmp/no-config-marker.log"
[[ ! -e $STOP_STATE ]] || { echo 'no-config guard stopped active container' >&2; exit 1; }
rm "$DATA_DIR/.deletions/gh-42"
MARKER_ON_STOP=1
rm -f "$STOP_STATE" "$START_STATE" "$REMOVE_STATE"
if "$repo/deploy/docker-run.sh" >"$tmp/racing-marker.log" 2>&1; then
  echo 'fresh marker during stop was ignored' >&2
  exit 1
fi
grep -q 'appeared while stopping' "$tmp/racing-marker.log"
[[ -e $STOP_STATE && -e $START_STATE && ! -e $REMOVE_STATE && -e $RUN_STATE ]] || {
  echo 'fresh marker did not preserve and restart old container' >&2
  exit 1
}
MARKER_ON_STOP=0
rm "$DATA_DIR/.deletions/gh-42"
STOP_FAIL=1
rm -f "$STOP_STATE" "$START_STATE" "$REMOVE_STATE" "$DOCKER_CALLS"
if "$repo/deploy/docker-run.sh" >"$tmp/stop-failed.log" 2>&1; then
  echo 'replacement continued after docker stop failed' >&2
  exit 1
fi
grep -q 'could not stop' "$tmp/stop-failed.log"
[[ ! -e $REMOVE_STATE && ! -e $DOCKER_CALLS && -e $RUN_STATE ]] || {
  echo 'failed stop removed or replaced the existing container' >&2
  exit 1
}
STOP_FAIL=0
printf 'BACKUP_ENABLED=1\nBACKUP_ENABLED=0\n' > "$BACKUP_CONFIG"
if "$repo/deploy/docker-run.sh" > /dev/null 2>&1; then echo 'duplicate opt-in was accepted' >&2; exit 1; fi
