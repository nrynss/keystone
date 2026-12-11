#!/usr/bin/env bash
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
name=$(date -u +%Y%m%dT%H%M%SZ)
incomplete=$(date -u -d "1 second ago" +%Y%m%dT%H%M%SZ)
eligible=$(date -u -d "23 hours ago" +%Y%m%dT%H%M%SZ)
stale=$(date -u -d "25 hours ago" +%Y%m%dT%H%M%SZ)
mkdir -p "$tmp/bin" "$tmp/backups/$name" "$tmp/backups/$incomplete" "$tmp/backups/$eligible" "$tmp/backups/$stale"
printf '{}' > "$tmp/backups/$name/manifest.json"
printf '{}' > "$tmp/backups/$eligible/manifest.json"
printf '{}' > "$tmp/backups/$stale/manifest.json"
printf 'student data' > "$tmp/backups/$name/student.rl"
printf 'incomplete' > "$tmp/backups/$incomplete/student.rl"
printf 'precreated by Keystone\n' > "$tmp/backups/.snapshot.lock"
chmod 400 "$tmp/backups/.snapshot.lock"
cat > "$tmp/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
if [[ " $* " == *' --head '* ]]; then printf '%s' "$HEAD_STATUS"; exit; fi
printf '%s\n' "$*" >> "$CALLS"
if flock --nonblock --exclusive "$BACKUP_DIR/.snapshot.lock" -c true; then touch "$UPLOAD_LOCK_FREE"; fi
[[ " $* " == *' If-None-Match: * '* ]] || { echo 'conditional create header missing' >&2; exit 1; }
if [[ ${PUT_STATUS:-200} == 412 ]]; then printf '412'; exit 22; fi
while (($#)); do
  if [[ $1 == --upload-file ]]; then cp "$2" "$UPLOAD"; printf '200'; break; fi
  shift
done
MOCK
cat > "$tmp/bin/age" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
if flock --nonblock --exclusive "$BACKUP_DIR/.snapshot.lock" -c true; then touch "$AGE_LOCK_FREE"; fi
while (($#)); do
  if [[ $1 == -o ]]; then cat > "$2"; exit; fi
  shift
done
exit 1
MOCK
chmod +x "$tmp/bin/"*
export BACKUP_ENABLED=1
export PATH="$tmp/bin:$PATH" BACKUP_DIR="$tmp/backups" R2_ACCESS_KEY_ID=access R2_SECRET_ACCESS_KEY=secret
export R2_ENDPOINT=https://abc.eu.r2.cloudflarestorage.com R2_BUCKET=keystone-backups AGE_RECIPIENT=age1test
export CALLS="$tmp/calls" UPLOAD="$tmp/upload" HEAD_STATUS=404 PUT_STATUS=200
export AGE_LOCK_FREE="$tmp/age-lock-free" UPLOAD_LOCK_FREE="$tmp/upload-lock-free"
export BACKUP_ENABLED=0
if "$repo/deploy/backup-upload.sh"; then echo 'disabled upload was accepted' >&2; exit 1; fi
export BACKUP_ENABLED=1
mv "$tmp/backups/.snapshot.lock" "$tmp/lock.saved"
if "$repo/deploy/backup-upload.sh" >"$tmp/missing-lock.log" 2>&1; then
  echo 'upload accepted a missing snapshot lock' >&2
  exit 1
fi
grep -q 'no complete snapshots found: expected a readable regular' "$tmp/missing-lock.log"
mv "$tmp/lock.saved" "$tmp/backups/.snapshot.lock"
[[ $(stat -c '%a' "$tmp/backups/.snapshot.lock") == 400 ]]
"$repo/deploy/backup-upload.sh"
[[ $(wc -l < "$CALLS") == 2 ]]
tar -tf "$UPLOAD" | grep -q "$name/student.rl"
! grep -q "$stale" "$CALLS"
[[ ! -e $AGE_LOCK_FREE ]]
[[ -e $UPLOAD_LOCK_FREE ]]
[[ $(cat "$tmp/backups/.snapshot.lock") == 'precreated by Keystone' ]]
[[ $(stat -c '%a' "$tmp/backups/.snapshot.lock") == 400 ]]
export PUT_STATUS=412
"$repo/deploy/backup-upload.sh"
[[ $(wc -l < "$CALLS") == 4 ]]
export PUT_STATUS=200
export HEAD_STATUS=200
"$repo/deploy/backup-upload.sh"
[[ $(wc -l < "$CALLS") == 4 ]]
export HEAD_STATUS=403
if "$repo/deploy/backup-upload.sh"; then echo 'expected HEAD failure' >&2; exit 1; fi
export R2_ENDPOINT=https://abc.r2.cloudflarestorage.com
if "$repo/deploy/backup-upload.sh"; then echo 'expected EU endpoint rejection' >&2; exit 1; fi
