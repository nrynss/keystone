#!/usr/bin/env bash
# Upload completed local snapshots as individually encrypted archives. Run as the backup user.
set -euo pipefail
umask 077
[[ ${BACKUP_ENABLED:-0} == 1 ]] || { echo "backup upload is not enabled" >&2; exit 1; }
: "${R2_ACCESS_KEY_ID:?}" "${R2_SECRET_ACCESS_KEY:?}" "${R2_ENDPOINT:?}" "${R2_BUCKET:?}" "${AGE_RECIPIENT:?}"
BACKUP_DIR=${BACKUP_DIR:-/srv/keystone/backups}
[[ $R2_ENDPOINT =~ ^https://[a-z0-9]+\.eu\.r2\.cloudflarestorage\.com$ ]] || { echo 'invalid EU R2 endpoint' >&2; exit 1; }
[[ $R2_BUCKET =~ ^[a-z0-9][a-z0-9.-]*[a-z0-9]$ ]] || { echo 'invalid bucket' >&2; exit 1; }
[[ $R2_ACCESS_KEY_ID =~ ^[A-Za-z0-9]+$ && $R2_SECRET_ACCESS_KEY =~ ^[A-Za-z0-9]+$ ]] || { echo 'invalid credentials' >&2; exit 1; }
[[ -d $BACKUP_DIR ]] || { echo "backup directory does not exist: $BACKUP_DIR" >&2; exit 1; }
# This is the same stable advisory lock Rust holds exclusively for staging cleanup, snapshot
# publication and pruning. Keep a shared lease only while tar reads local files, then upload the
# private encrypted spool without blocking retention. The systemd uploader has ProtectSystem=strict,
# so it opens the Rust-created lock read-only and never creates or modifies it.
snapshot_lock="$BACKUP_DIR/.snapshot.lock"
if [[ ! -f $snapshot_lock || -L $snapshot_lock || ! -r $snapshot_lock ]]; then
  echo "no complete snapshots found: expected a readable regular $snapshot_lock; start Keystone with backups enabled to initialize it" >&2
  exit 1
fi
if ! exec {snapshot_lock_fd}<"$snapshot_lock"; then
  echo "cannot open snapshot lock read-only: $snapshot_lock" >&2
  exit 1
fi
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# Keep the secret out of curl's argument list; the directory and config are private.
printf 'user = "%s:%s"\n' "$R2_ACCESS_KEY_ID" "$R2_SECRET_ACCESS_KEY" > "$work/curl.conf"
found=0
for snapshot in "$BACKUP_DIR"/*; do
  [[ -d $snapshot && ! -L $snapshot && -f $snapshot/manifest.json && ! -L $snapshot/manifest.json ]] || continue
  name=${snapshot##*/}
  [[ $name =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || continue
  # Never resurrect an expired object after a long outage: its lifecycle starts at upload.
  taken=$(date -u -d "${name:0:8} ${name:9:2}:${name:11:2}:${name:13:2} UTC" +%s)
  now=$(date -u +%s)
  if (( taken > now || now - taken >= 86400 )); then
    echo "skipping snapshot outside 24-hour upload window: $name" >&2
    continue
  fi
  found=1
  url="$R2_ENDPOINT/$R2_BUCKET/$name.tar.age"
  # Never overwrite an existing object: doing so would reset lifecycle retention.
  status=$(curl --connect-timeout 10 --max-time 30 --silent --show-error --output /dev/null --write-out '%{http_code}' --head --aws-sigv4 'aws:amz:auto:s3' --config "$work/curl.conf" "$url")
  if [[ $status == 200 ]]; then continue; fi
  [[ $status == 404 ]] || { echo "R2 HEAD failed: HTTP $status" >&2; exit 1; }
  flock --shared "$snapshot_lock_fd"
  if [[ ! -d $snapshot || -L $snapshot || ! -f $snapshot/manifest.json || -L $snapshot/manifest.json ]]; then
    flock --unlock "$snapshot_lock_fd"
    continue
  fi
  found=1
  tar -C "$BACKUP_DIR" -cf - -- "$name" | age -r "$AGE_RECIPIENT" -o "$work/snapshot.tar.age"
  flock --unlock "$snapshot_lock_fd"
  if response=$(curl --connect-timeout 10 --max-time 120 --fail --silent --show-error --aws-sigv4 'aws:amz:auto:s3' --config "$work/curl.conf" --header 'If-None-Match: *' --upload-file "$work/snapshot.tar.age" --output /dev/null --write-out '%{http_code}' "$url"); then
    curl_status=0
  else
    curl_status=$?
  fi
  if [[ $response == 412 && $curl_status == 22 ]]; then
    echo "already uploaded by another writer: $name"
  elif [[ $curl_status != 0 ]]; then
    echo "R2 upload failed: curl exit $curl_status (HTTP ${response:-unknown})" >&2
    exit 1
  elif [[ $response =~ ^2[0-9][0-9]$ ]]; then
    echo "uploaded $name"
  else
    echo "R2 upload failed: HTTP ${response:-unknown}" >&2
    exit 1
  fi
  rm -f "$work/snapshot.tar.age"
done
[[ $found == 1 ]] || { echo 'no eligible complete snapshots found inside the 24-hour upload window' >&2; exit 1; }
