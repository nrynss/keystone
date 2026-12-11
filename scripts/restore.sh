#!/usr/bin/env bash
# Restore a local snapshot directory or an age-encrypted tar archive into a NEW directory.
# For an archive set AGE_IDENTITY to the off-host age identity file.
set -euo pipefail
if [[ $# != 2 ]]; then echo 'usage: restore.sh <snapshot-directory|snapshot.tar.age> <new-data-directory>' >&2; exit 2; fi
script_dir=$(cd "$(dirname "$0")" && pwd)
exec python3 "$script_dir/restore.py" "$1" "$2"
