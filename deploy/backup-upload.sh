#!/usr/bin/env bash
# Upload completed local snapshots as individually encrypted archives. Run as the backup user.
set -euo pipefail
umask 077
: "${R2_ACCESS_KEY_ID:?}" "${R2_SECRET_ACCESS_KEY:?}" "${R2_ENDPOINT:?}" "${R2_BUCKET:?}" "${AGE_RECIPIENT:?}"
BACKUP_DIR=${BACKUP_DIR:-/srv/keystone/backups}
[[ $R2_ENDPOINT =~ ^https://[a-z0-9]+\.eu\.r2\.cloudflarestorage\.com$ ]] || { echo 'invalid EU R2 endpoint' >&2; exit 1; }
[[ $R2_BUCKET =~ ^[a-z0-9][a-z0-9.-]*[a-z0-9]$ ]] || { echo 'invalid bucket' >&2; exit 1; }
[[ $R2_ACCESS_KEY_ID =~ ^[A-Za-z0-9]+$ && $R2_SECRET_ACCESS_KEY =~ ^[A-Za-z0-9]+$ ]] || { echo 'invalid credentials' >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# Keep the secret out of curl's argument list; the directory and config are private.
printf 'user = "%s:%s"\n' "$R2_ACCESS_KEY_ID" "$R2_SECRET_ACCESS_KEY" > "$work/curl.conf"
found=0
for snapshot in "$BACKUP_DIR"/*; do
  [[ -d $snapshot && ! -L $snapshot && -f $snapshot/manifest.json && ! -L $snapshot/manifest.json ]] || continue
  name=${snapshot##*/}
  [[ $name =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || continue
  found=1
  url="$R2_ENDPOINT/$R2_BUCKET/$name.tar.age"
  # Never overwrite an existing object: doing so would reset lifecycle retention.
  status=$(curl --silent --show-error --output /dev/null --write-out '%{http_code}' --head --aws-sigv4 'aws:amz:auto:s3' --config "$work/curl.conf" "$url")
  if [[ $status == 200 ]]; then continue; fi
  [[ $status == 404 ]] || { echo "R2 HEAD failed: HTTP $status" >&2; exit 1; }
  tar -C "$BACKUP_DIR" -cf - -- "$name" | age -r "$AGE_RECIPIENT" -o "$work/snapshot.tar.age"
  curl --fail --silent --show-error --aws-sigv4 'aws:amz:auto:s3' --config "$work/curl.conf" --upload-file "$work/snapshot.tar.age" "$url" > /dev/null
  rm -f "$work/snapshot.tar.age"
  echo "uploaded $name"
done
[[ $found == 1 ]] || { echo 'no complete snapshots found' >&2; exit 1; }
