# Hosting keystone.nryn.dev

How the hosted Keystone runs: one container on the Hetzner box `foleyflow`, behind Traefik and
Cloudflare, in the same way as the box's other apps. This page is the operator guide. It is owned by
[issue #31](https://github.com/nrynss/keystone/issues/31). [mcp.md, *Hosted*](mcp.md#hosted-public-mode)
is the contract for public mode itself: sign-in, flags, limits.

The pieces:

| Piece | What it does |
|---|---|
| `Dockerfile` | Builds the dashboard (Node), the release binary (Rust, the toolchain CI pins) and an image layer holding the bge model, then copies them into a distroless image that runs as uid 65532. `/healthz` reports the commit given as `KEYSTONE_COMMIT` at build time. |
| `.github/workflows/image.yml` | Manual. Builds the image and pushes it to `ghcr.io/nrynss/keystone`, tagged with the commit SHA and `latest`. The job summary has the digest. |
| `.github/workflows/deploy.yml` | Manual, with a `digest` input. Copies `deploy/` to the box over SSH and runs `redeploy.sh` there. |
| `deploy/docker-run.sh` | Starts or replaces the `keystone` container: memory cap, `proxy` network, data, env file, secret files, Traefik labels, public-mode flags. You can run it by hand on the box. |
| `deploy/redeploy.sh` | Pulls an image by digest, runs `docker-run.sh`, checks `/healthz` through Traefik for the image's commit, rolls back on failure, and prunes old Keystone images. |

Throughout, `<digest>` is the `sha256:...` digest that the image workflow prints.

## Prerequisites (the owner does these by hand)

### GitHub OAuth app

GitHub, *Settings → Developer settings → OAuth Apps → New OAuth App*:

| Field | Value |
|---|---|
| Application name | `Keystone` |
| Homepage URL | `https://keystone.nryn.dev` |
| Authorization callback URL | `https://keystone.nryn.dev/oauth/github/callback` |
| Enable Device Flow | off |

Keystone builds the callback URL as `{base}/oauth/github/callback` (`src/mcp/auth.rs`). Keep the
client ID for `/etc/keystone/env`. Generate a client secret and put it straight into the secret
file on the box (below). It belongs nowhere else.

### Resend (email sign-in)

Email sign-in is optional. It is on only when both the key file and `--email-from` are set, and
`docker-run.sh` sets the flag only when the key file exists. Turning it on for the hosted server
is exactly steps 1–3 below plus a redeploy with the key file in place; until then the public
pages say GitHub sign-in only — they read `/auth/config` and claim email sign-in only when this
server has it configured (#74), so there is nothing to fix in the words when it is switched on.

1. The sending domain is `send.nryn.dev`, already verified in Resend and shared with another of
   the owner's apps (its DKIM record is `resend._domainkey.send.nryn.dev`, SPF and MX on
   `send.send.nryn.dev`). Both apps count against the same Resend account's daily sending limit.
   A fresh setup would add its own sending domain and the SPF, DKIM and DMARC records Resend
   lists, as DNS-only records in Cloudflare.
2. Create an API key with *Sending access* for that domain only. Put it straight into
   `/etc/keystone/secrets/resend-api-key` on the box. (As deployed on 2026-12-11, the box holds
   the other app's existing key. Replacing it with a Keystone-only sending key limits what a
   compromise of the box could do in the Resend account.)
3. The sender is `Keystone <sign-in@send.nryn.dev>` (`EMAIL_FROM` in `docker-run.sh`).
4. Resend's free plan sends 100 emails a day, which is Keystone's default
   `email_sends_per_day`. If the plan allows more, raise it with
   `KEYSTONE_LIMITS=email_sends_per_day=N`. The count is kept in memory, so a restart resets it.

### Cloudflare DNS record

In the `nryn.dev` zone, add an **A** record named `keystone` with the value `167.233.247.107`,
**proxied** (orange cloud). The box's other hostnames use the same kind of record.

Traefik gets the origin certificate by DNS-01 with its own Cloudflare token, so no port or record
beyond this one is needed. Within a minute of the first deploy, check the origin certificate on
the box (runbook §5.1):

```sh
echo | openssl s_client -servername keystone.nryn.dev -connect 127.0.0.1:443 2>/dev/null \
  | openssl x509 -noout -subject -enddate
```

`subject=CN=TRAEFIK DEFAULT CERT` means issuance failed. Read `docker logs --tail 200 traefik`.

### Cloudflare WAF skip rule

Cloudflare challenges traffic it takes for bots, and it does this to the box's datacenter IP (see
the runbook, §3). Connectors such as claude.ai call `/mcp`, the `/.well-known/` metadata and the
OAuth endpoints from their own servers. A challenge page there breaks the connection, because no
browser is present to solve it.

Add the rule under *Security → WAF → Custom rules → Create rule*:

- **Name:** `keystone connector endpoints`
- **Expression** (in *Edit expression*):

  ```
  (http.host eq "keystone.nryn.dev" and (http.request.uri.path eq "/mcp" or starts_with(http.request.uri.path, "/.well-known/") or starts_with(http.request.uri.path, "/oauth/")))
  ```

- **Action:** *Skip*. Tick everything offered: *All remaining custom rules*, *All rate limiting
  rules*, *All managed rules*, and the *Security Level*, *Browser Integrity Check* and *Super Bot
  Fight Mode* features where listed. Tick *Log matching requests*.
- **Order:** first.

Cloudflare's documentation says the free plan's *Bot Fight Mode* cannot be skipped by a custom
rule. If the zone has it on and connector requests still get `cf-mitigated: challenge`, turn Bot
Fight Mode off for the zone. Keystone's own limits (mcp.md, *Abuse limits*) still apply to these
paths.

Two notes on the rule:

- `/oauth/authorize` and `/oauth/github/callback` open in the student's browser, which can pass a
  challenge. They match the rule anyway because the whole prefix is simpler.
- The sign-in pages under `/auth/*` and the dashboard stay covered, because a browser loads them.

To test from a workstation, not from the box:

```sh
curl -sS -i https://keystone.nryn.dev/.well-known/oauth-protected-resource | head -20
```

The result should be `200` with JSON, and no `cf-mitigated` header.

### GitHub repository

- **Package visibility.** After the first image run, set the `keystone` package to **public**
  under the account's *Packages → keystone → Package settings*. The box pulls anonymously and
  holds no registry credential, as for `thutapi`. If you keep the package private, run
  `docker login ghcr.io` on the box with a read-only token instead.
- **Deploy secrets.** These are repository or `production` environment secrets for
  `deploy.yml`:

  | Secret | Value |
  |---|---|
  | `DEPLOY_HOST` | `167.233.247.107`, or `user@host`; `root@` is assumed when no user is given |
  | `DEPLOY_SSH_KEY` | private key of a deploy key authorised on the box (no passphrase) |
  | `DEPLOY_KNOWN_HOSTS` | the box's line(s) from `ssh-keyscan 167.233.247.107`, checked against the host's real key |

- **The `production` environment.** Create it yourself before the first deploy, under
  *Settings → Environments*: restrict deployment branches to `main`, add yourself as a required
  reviewer if you want a click before each deploy, and store the three secrets above as
  **environment** secrets, not repository secrets. An environment GitHub creates on first use has
  no rules. Both workflows also refuse to run from any ref but `main`, since `deploy.yml` runs
  `deploy/*.sh` from the ref as root on the box.
- **Authorise the deploy key on the box.** Generate a dedicated key pair
  (`ssh-keygen -t ed25519 -N '' -C keystone-deploy`), append the public half to
  `/root/.ssh/authorized_keys` on `foleyflow`, and store the private half as `DEPLOY_SSH_KEY`.

## On the box

All of this runs as root on `foleyflow`.

### Directories and the env file

```sh
install -d -m 0700 -o 65532 -g 65532 /srv/keystone/data
install -d -m 0755 /srv/keystone/deploy
install -d -m 0700 /etc/keystone /etc/keystone/secrets
install -m 0600 /dev/null /etc/keystone/env
```

`/srv/keystone/data` must be owned by uid **65532**, the distroless `nonroot` user, because the
container writes its stores there. `docker-run.sh` corrects the ownership if it is wrong.

`/etc/keystone/env` (mode `0600`) is passed with `docker run --env-file`. Docker reads each line
as `NAME=value` with no quoting, so write values bare. The template:

```sh
# /etc/keystone/env (mode 0600). Read by `docker run --env-file`: NAME=value, no quotes.

# GitHub OAuth app client id (public, but kept here with its secret's settings).
KEYSTONE_GITHUB_CLIENT_ID=<github-oauth-client-id>

# Log filter. `info` is the default; never add rmcp=debug in production (it logs answer keys).
RUST_LOG=info

# Optional abuse-limit overrides, comma separated (docs/mcp.md, Abuse limits). For example, many
# claude.ai users share register and calls budgets:
#KEYSTONE_LIMITS=register=60/1s,calls=600/100ms,email_sends_per_day=100

# Sign-up is OPEN (owner's decision, #31): any GitHub account can sign in, and any email
# address too when email sign-in is on (the Resend key file above).
# To restrict it, uncomment one or both. GitHub ids or logins, and addresses or @domains:
#KEYSTONE_ALLOW_GITHUB=<github-login-or-id>,<github-login-or-id>
#KEYSTONE_ALLOW_EMAIL=<address-or-@domain>

# The operator's student id (gh-<id> or em-<hash>): the one signed-in account that may open
# /operator, the all-students list (#74). Not a secret, but it names the operator, so it lives
# in this 0600 file rather than in docker-run.sh. Unset (or empty): nobody may open /operator.
#KEYSTONE_OPERATOR=gh-<github-user-id>
```

Secret values never go in this file. They go in files under `/etc/keystone/secrets`, each mounted
read-only into the container:

```sh
# Paste each value at the prompt, then press Ctrl-D. Nothing lands in shell history.
umask 077
cat > /etc/keystone/secrets/github-client-secret
cat > /etc/keystone/secrets/resend-api-key        # only if email sign-in is wanted
chown 65532:65532 /etc/keystone/secrets/*
chmod 0400 /etc/keystone/secrets/*
```

| File | Mounted at | Passed as |
|---|---|---|
| `github-client-secret` | `/run/secrets/github-client-secret` | `--github-client-secret-file` |
| `resend-api-key` | `/run/secrets/resend-api-key` | `KEYSTONE_RESEND_API_KEY_FILE`, plus `--email-from` |

The files are owned by 65532 because the container reads them as that user. The directory stays
root-only (`0700`).

### Firewall and the client-address header

Keystone runs with `--client-ip-header CF-Connecting-IP`, so its per-address rate limits use the
address Cloudflare reports. That header is only trustworthy if every request reaches Keystone
through Cloudflare and then Traefik. Check these hold before the first deploy, and again after
any firewall change (#31, T7.1's note):

- **No published port.** `docker-run.sh` publishes none, and Keystone is reachable only on the
  `proxy` network. `docker port keystone` must print nothing.
- **Only Traefik routes to it**, through the one `Host(\`keystone.nryn.dev\`)` router.
- **Origin reachability.** UFW allows 80 and 443 from anywhere (runbook §3). Anyone who knows
  the IP can therefore reach Traefik directly with `Host: keystone.nryn.dev` and a forged
  `CF-Connecting-IP`, and spread their requests across rate-limit buckets. To close that, restrict
  80 and 443 to [Cloudflare's published ranges](https://www.cloudflare.com/ips/). That change
  affects every app on the box, so it is the owner's call and a runbook change. Docker-published
  ports bypass UFW's INPUT chain, so the restriction must go in the `DOCKER-USER` chain, not only
  in `ufw allow`. Until then, **the per-address limits do nothing against anyone who knows the
  origin IP**: each forged address gets a fresh bucket, so the `register`, `calls`, sign-in flow
  and per-address email limits can all be sidestepped. Sign-in itself, the per-account limits,
  the storage quotas and the global caps still hold. The global caps can be exhausted, though: a
  flood of email sends can use up `email_sends_per_day` and turn email sign-in off for everyone
  until the next day or a restart.

## Running it

### Build the image

```sh
gh workflow run image.yml --ref main
gh run watch "$(gh run list --workflow image.yml --limit 1 --json databaseId --jq '.[0].databaseId')"
```

The job summary shows the commit, the tags `ghcr.io/nrynss/keystone:<sha>` and `:latest`, and
the **digest**. Docker layers are cached in the GitHub Actions cache, so a run that changes only
Rust sources skips the web and model stages.

To build locally (for example, to measure memory), run:

```sh
docker build --build-arg KEYSTONE_COMMIT="$(git rev-parse HEAD)" -t keystone:local .
```

The Dockerfile works with Docker's legacy builder as well as with BuildKit. A cold build took about
10 minutes locally, of which the release build was 4 minutes. The image is about 400 MB
unpacked and 124 MB compressed. Most of that is the model (133 MB) and the binary (107 MB,
with ONNX Runtime linked in).

### Deploy

```sh
gh workflow run deploy.yml -f digest=<digest>
```

`redeploy.sh` on the box takes these steps:

1. It pulls `ghcr.io/nrynss/keystone@<digest>` and reads the image's commit from its
   `org.opencontainers.image.revision` label.
2. It replaces the container with `docker-run.sh`.
3. It polls `https://keystone.nryn.dev/healthz` through Traefik on the box (`curl -k --resolve
   keystone.nryn.dev:443:127.0.0.1`) until the response reports that commit. Cloudflare
   challenges requests from the box's own IP, so the check bypasses the edge.
4. On failure it starts the previous image again and the workflow fails.
5. On success it removes Keystone images other than the running one and the previous one,
   then any dangling images. It never runs `docker image prune -a`, so other apps' rollback
   images survive.

The production workflow sets `CIMD_ORIGINS` to `https://chatgpt.com/oauth/` so ChatGPT can
connect with its client metadata document. Use the same setting when deploying by hand:

```sh
CIMD_ORIGINS=https://chatgpt.com/oauth/ /srv/keystone/deploy/redeploy.sh <digest>
# or only start the container, with no health gate:
CIMD_ORIGINS=https://chatgpt.com/oauth/ IMAGE=ghcr.io/nrynss/keystone@<digest> /srv/keystone/deploy/docker-run.sh
```

### Verify

From a workstation, through Cloudflare:

```sh
curl -sS https://keystone.nryn.dev/healthz
# {"commit":"<full sha of the deployed commit>","status":"ok","version":"0.1.0"}
```

On the box, through the origin:

```sh
curl -k -sS --resolve keystone.nryn.dev:443:127.0.0.1 https://keystone.nryn.dev/healthz
docker inspect keystone --format '{{.Config.Image}} {{.HostConfig.Memory}} {{.Config.User}}'
docker logs keystone 2>&1 | grep -E 'public mode on|embedding model loaded|open sign-up|error'
```

The logs should show `embedding model loaded` a few seconds after the start, with no download.
They should also show the open sign-up warning. That warning is expected, because sign-up is
open by the owner's decision.

Then connect a claude.ai custom connector to `https://keystone.nryn.dev/mcp`, sign in, and call
`next_to_study` (#31's *Done when*).

### Roll back

Every image stays in GHCR under its digest. Deploy an older one:

```sh
gh run list --workflow image.yml        # find the older run; its summary has the digest
gh workflow run deploy.yml -f digest=<older digest>
```

`redeploy.sh` also rolls back by itself when the health check fails. Store files are not
migrated down, so an image older than a schema change may refuse the stores. Read the logs if
the rollback's health check fails.

Do not roll back to a pre-#32 image while `/srv/keystone/data/.deletions` contains a valid
account marker. Those images ignore pending deletion markers. Keep a deletion-aware image
running until recovery finishes and clears the marker; `docker-run.sh` checks this before
stopping the active container when the selected image lacks deletion support.

### Back up `/srv/keystone/data`

The directory holds one Relate store per student (`*.rl`) and the auth store
(`.auth/auth.rl`: accounts, clients, tokens). An open store is locked and written in place, so a
copy of a running container's files may be inconsistent. Stop the container for the copy, which
takes a few seconds of downtime:

```sh
ts=$(date -u +%Y%m%dT%H%M%SZ)
docker stop --time 30 keystone
tar -C /srv/keystone -czf "/root/keystone-data-$ts.tar.gz" data
docker start keystone
```

`docker stop` checkpoints every open store before exiting. Move the archive off the box and
encrypt it, because the auth store holds token hashes and account emails. To restore, stop the
container, replace `/srv/keystone/data` with the archive's `data/`, run
`chown -R 65532:65532 /srv/keystone/data`, and start the container.

### Server snapshots and restore

HTTP mode can be configured with `--backup-dir DIR --backup-every 1d --backup-keep 14`.
The interval accepts positive integer `s`, `m`, `h` or `d` units; the defaults are one day
and 14 UTC dates. Retention keeps the newest complete snapshot for each date, so restarts
do not shorten the window. Backups are off unless a directory is specified. The server
snapshots on startup and then at the interval; writes to each store wait while its snapshot
is copied. Each snapshot contains `manifest.json` with SHA-256 hashes and sizes. Incomplete
snapshots have no manifest and are removed at the next snapshot start; failed runs also remove
their private plaintext staging directory. Public `/healthz` reports the
last successful snapshot time and a failure counter; details are in server logs. These
snapshots are per-file consistent, not a single simultaneous transaction across stores.
On shutdown, the server requests snapshot cancellation before draining requests. Connection-gate
waits and file copies stop cooperatively; a Relate checkpoint or filesystem sync already underway
cannot be interrupted. Keystone joins that capture before closing stores, so an unusually slow
checkpoint or sync can delay shutdown.

Restore into a new, non-existing directory with `scripts/restore.sh SNAPSHOT DIR`, with
`KEYSTONE_BIN` set to the binary if it is not on PATH. To restore an encrypted archive,
set `AGE_IDENTITY` to the private identity file on the recovery machine and give the
`.tar.age` file as SNAPSHOT. The restore verifies the manifest before writing the new data
directory atomically after validation. Restore refuses an existing target. Treat both scratch
data and temporary decrypted archives as sensitive. The hosted off-box restore was verified as
recorded below. When backups are enabled in public mode, the default
`--data/.auth/auth.rl` auth store is included as `.auth/auth.rl` in the snapshot. A custom auth
store is supported when it is a regular single-file path ending in `.rl`; backup restore places
that file at the default `.auth/auth.rl` location. Directory-based auth stores are refused when
backups are enabled.

### Off-box uploader

`deploy/backup-upload.sh` and `deploy/keystone-backup.{service,timer}` are installed by
deployment, but deployment does not itself enable or start the timer. The hosted timer is active.
The configured private EU R2 bucket lifecycle deletes objects 14 days after upload.

The host needs `age`, `curl` with AWS SigV4 support, `tar` and util-linux `setpriv` at
`/usr/bin/setpriv`. The service switches to uid/gid 65532 with `setpriv`, so no matching host
account or NSS entry is needed. It reads the R2
credentials and EU endpoint from `/etc/keystone/secrets/r2-backup` and the public recipient
from `/etc/keystone/backup.conf`:

```ini
BACKUP_ENABLED=1
AGE_RECIPIENT=age1...public-key...
```

Install this public configuration as a root-owned regular `/etc/keystone/backup.conf`, mode
0644 or 0600. Without the explicit `BACKUP_ENABLED=1`, neither the server nor uploader
starts backup work. On the next deploy, the server uses `/srv/keystone/backups` (created
mode 0700, owned by 65532) and takes snapshots with a daily interval and 14-date retention.
The uploader reads the same directory. After review, install `age` and explicitly enable
the already-installed timer with `systemctl enable --now keystone-backup.timer`. Disabling
backups requires setting `BACKUP_ENABLED=0`, redeploying the container, and stopping the timer;
the uploader also refuses to run while disabled. Rollback to an older image probes its CLI
and starts it without backup flags when unsupported, so local snapshots pause during rollback.
The opt-in file contains only public configuration; keep R2 credentials in their separate
mode-0400 secrets file.

The packaged host age 1.2.1 supports classic X25519 recipients; generate the identity
on the recovery machine with a compatible `age-keygen` (with age 1.4, use
`age-keygen -pq=false`). Keep the age private identity off the server. The service runs as uid/gid 65532, which must
be able to read both configuration files and snapshots. It uploads only timestamp-named
snapshot directories containing `manifest.json`; it does not overwrite existing R2 objects,
so retries do not extend their lifecycle. It uses R2's conditional `If-None-Match: *` create; a
concurrent uploader that loses the race treats HTTP 412 as already uploaded. A shared `.snapshot.lock`
lease protects the local tar read from retention pruning, then releases before network upload. The
timer runs hourly and uploads only snapshots younger
than 24 hours, preventing a long outage from backfilling older personal data. R2 expiry runs from
upload, so an uploaded object expires after 14 days and may remain about 15 days after capture. It
streams the archive into age and uploads the
encrypted file. Each R2 request has a finite connection and total deadline. Check
`journalctl -u keystone-backup.service` for errors.


### Hosted restore verification (2026-12-11)

[Deploy run 48804771562](https://github.com/nrynss/keystone/actions/runs/48804771562)
rolled out the backup-enabled service. The first hosted snapshot was `20261211T144024Z`;
`/healthz` reported a successful snapshot and zero failures. The hourly
`keystone-backup.timer` was active. The encrypted object was fetched back from the private
EU R2 bucket and restored on a recovery machine with the private age identity off-host.
`scripts/restore.sh` verified the manifest and files in **0.11 seconds**. For the historical
comparison, an authorized private check used the same identity against live and restored study
data; `progress` counts matched, and `why` for an existing practising topic matched
prerequisites, status, evidence and blocking. The identity and requests were not included in this
record. The real record contained no mastered topic, so a separate synthetic mastered-history
round trip checked the same tools and matched. A second scratch server used public mode bound
only to loopback, opened the restored auth store, and passed a Host-checked `/healthz` request.
It used dummy GitHub client credentials; no external provider login was attempted. This is one
point-in-time test, not a guarantee that every future backup will restore. The hosted
throwaway-account deletion check still awaits the one-time sign-in code and is not claimed here.

The following sanitized procedure shows how to restore a currently retained object. Choose a
snapshot ID and supply the private R2 curl configuration and age identity on the recovery
machine; do not print credentials or publish the restored files. The scratch target must not
exist. A private temporary directory holds the encrypted archive and restored data. The curl
configuration supplies the bucket-scoped credentials, as in the uploader; `R2_ENDPOINT` is the
EU endpoint and `R2_BUCKET` the private bucket. For tool comparisons, use a synthetic or
operator-controlled fixture snapshot and its fixture identity. A comparison against hosted
personal data requires explicit authorization and the same identity on live and restored data;
keep the identity and all requests private. The historical first hosted snapshot was
`20261211T144024Z`; it may no longer be retained.

```bash
# Bash is required for the `time` reserved word below.
set -euo pipefail
umask 077
work=$(mktemp -d)
snapshot=${SNAPSHOT_ID:?set an ID for a currently retained snapshot}
student=${STUDY_ID:?set an identity present in the restored data}
archive="$work/snapshot.tar.age"
scratch_data="$work/restored"
curl --fail --silent --show-error --aws-sigv4 'aws:amz:auto:s3' \
  --config "$R2_CURL_CONFIG" \
  "$R2_ENDPOINT/$R2_BUCKET/$snapshot.tar.age" -o "$archive"
time env AGE_IDENTITY="$RECOVERY_IDENTITY" KEYSTONE_BIN="$KEYSTONE_BIN" \
  scripts/restore.sh "$archive" "$scratch_data"
# Run in one terminal; point a local MCP client at the exact student-scoped loopback URL.
"$KEYSTONE_BIN" serve --http --data "$scratch_data" --addr 127.0.0.1:7878
```

Use a local MCP client at
`http://127.0.0.1:7878/students/$student/mcp` and only sanitized/operator-controlled fixture
data for repeat comparisons. Do not include student identifiers, topic names, or request
contents in logs or the rollout record. Any repeat of the historical live comparison requires
explicit authorization and the same identity on both sides; keep that identity and all requests
private and out of the record.

After stopping the loopback study server, return to the Bash shell that set `scratch_data` and
start a second scratch instance in public mode to check that the restored auth store opens. The
guard below requires the restore to contain an existing regular auth-store file before startup,
so the server cannot create an empty one and appear to pass. Pass the restored data directory
explicitly. Use the test Host value `keystone.nryn.dev` and dummy provider credentials; the
service is bound only to loopback, and no provider login is performed:

```bash
set -euo pipefail
auth_store="$scratch_data/.auth/auth.rl"
if [[ ! -f "$auth_store" || -L "$auth_store" ]]; then
  echo "restored auth store is missing or is not a regular file: $auth_store" >&2
  exit 1
fi
KEYSTONE_GITHUB_CLIENT_ID=dummy-client-id \
KEYSTONE_GITHUB_CLIENT_SECRET=dummy-client-secret \
  "$KEYSTONE_BIN" serve --http --public-host keystone.nryn.dev \
    --data "$scratch_data" --auth-store "$auth_store" \
    --addr 127.0.0.1:7879 \
    --client-ip-header none
```

In another terminal, the explicit Host header lets public mode accept the health request while
the listener remains on loopback:

```sh
curl --fail --silent --show-error -H 'Host: keystone.nryn.dev' \
  http://127.0.0.1:7879/healthz
```

Keep the scratch data and ciphertext private and remove them securely after the test. Do not
expose stdio, use real student identifiers, paste private keys, or record MCP request contents.
The recorded result was: manifest and files verified; restore 0.11 s; auth store opened; counts
and `why` fields matched. No student identifiers, topic names, email addresses, keys, credentials
or backup contents are included in this record.

### Logs

```sh
docker logs --tail 200 keystone
docker logs --since 1h -f keystone
docker logs --tail 200 traefik 2>&1 | grep -i keystone
```

Logs go to stderr at `info`. Set `RUST_LOG` in the env file and redeploy to change the level.
The container uses the Docker daemon's default log driver. If that driver is `json-file`, cap it
in `/etc/docker/daemon.json` (`max-size`, `max-file`) rather than per container.

## Memory

The container runs with `--memory 768m --memory-swap 768m`: a hard cap with no swap. The box
has 3.7 GiB and no swap, so the cap protects the other apps. When Keystone reaches the cap, the
kernel kills Keystone alone (`CONSTRAINT_MEMCG`), not the whole host, and Docker restarts it.

What uses the memory:

- the bge model and ONNX Runtime, loaded once at start (see *Idle*, below);
- each open store, up to `--capacity` (64 by default; the least recently used are closed past
  it);
- recall's embedding of each query, which runs the model;
- the background sync that embeds new concepts.

### Measure under load

1. Note the idle figure after a deploy:

   ```sh
   docker stats --no-stream keystone
   cat /sys/fs/cgroup/system.slice/docker-$(docker inspect -f '{{.Id}}' keystone).scope/memory.peak
   ```

   `memory.peak` is the cgroup's high-water mark since the container started, page cache
   included. That is the figure the cap is enforced against.
2. Run a recall-heavy session. With a claude.ai connector or the `bench` mode, add a few hundred
   concepts across several students. That makes the background sync embed them. Then call
   `recall` repeatedly and open several dashboards. Watch the memory meanwhile:

   ```sh
   while sleep 2; do docker stats --no-stream --format '{{.MemUsage}} {{.CPUPerc}}' keystone; done
   ```

3. Read `memory.peak` again, and check for OOM kills:

   ```sh
   docker inspect keystone --format 'OOMKilled={{.State.OOMKilled}} restarts={{.RestartCount}}'
   journalctl -k --since today | grep -i -E 'oom|memcg' | tail
   ```

4. Keep the cap at least 1.5 times the observed peak. If the peak passes about 500 MiB, raise
   the cap (`MEMORY_LIMIT=1g` for `docker-run.sh`), or lower `--capacity`, and update the runbook's
   headroom table.

### Idle

Measured on a local build of commit c79081c, with the model loaded and no store open:
**191 MiB** (`docker stats`), about a quarter of the cap. That figure includes the about
130 MB model. Record the box's own figure in the runbook after the first deploy.
