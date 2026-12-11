#!/usr/bin/env bash
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/backups/20261211T010203Z" "$tmp/backups/20261211T020304Z"
printf '{}' > "$tmp/backups/20261211T010203Z/manifest.json"
printf 'student data' > "$tmp/backups/20261211T010203Z/student.rl"
printf 'incomplete' > "$tmp/backups/20261211T020304Z/student.rl"
cat > "$tmp/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
if [[ " $* " == *' --head '* ]]; then printf '%s' "$HEAD_STATUS"; exit; fi
printf '%s\n' "$*" >> "$CALLS"
while (($#)); do
  if [[ $1 == --upload-file ]]; then cp "$2" "$UPLOAD"; break; fi
  shift
done
MOCK
cat > "$tmp/bin/age" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
while (($#)); do
  if [[ $1 == -o ]]; then cat > "$2"; exit; fi
  shift
done
exit 1
MOCK
chmod +x "$tmp/bin/"*
export PATH="$tmp/bin:$PATH" BACKUP_DIR="$tmp/backups" R2_ACCESS_KEY_ID=access R2_SECRET_ACCESS_KEY=secret
export R2_ENDPOINT=https://abc.eu.r2.cloudflarestorage.com R2_BUCKET=keystone-backups AGE_RECIPIENT=age1test
export CALLS="$tmp/calls" UPLOAD="$tmp/upload" HEAD_STATUS=404
"$repo/deploy/backup-upload.sh"
[[ $(wc -l < "$CALLS") == 1 ]]
tar -tf "$UPLOAD" | grep -q '20261211T010203Z/student.rl'
export HEAD_STATUS=200
"$repo/deploy/backup-upload.sh"
[[ $(wc -l < "$CALLS") == 1 ]]
export HEAD_STATUS=403
if "$repo/deploy/backup-upload.sh"; then echo 'expected HEAD failure' >&2; exit 1; fi
export R2_ENDPOINT=https://abc.r2.cloudflarestorage.com
if "$repo/deploy/backup-upload.sh"; then echo 'expected EU endpoint rejection' >&2; exit 1; fi
