# Runbook

How Undercroft runs in production, and how to look after it. Commands are run on the
server as the non-root sudo user unless they say otherwise.

**Contents:** [Hosting](#hosting) · [Layout](#layout) · [Provisioning](#provisioning) ·
[API keys](#api-keys) · [Deploy, upgrade, rollback](#deploy-upgrade-and-rollback) ·
[Migrations](#migrations) · [Bulk datasets](#bulk-datasets) · [Disk](#disk) ·
[Memory](#memory) · [Backups](#backups) · [Restore](#restore) ·
[Secrets](#secrets) · [Logs and metrics](#logs-and-metrics) ·
[Launch checklist](#launch-checklist)

## Hosting

Decided in PR 5.5, by the maintainer: **one self-managed VPS running Docker Compose**,
not Fly.io (the roadmap's default).

- **Server:** x86-64 (amd64), 8 GB RAM, 50 GB disk. Debian 13 minimal, with Docker Engine
  and the Compose plugin from Docker's apt repository. SSH keys only, a non-root sudo
  user, and a firewall that allows only 22, 80 and 443.
- **Domain:** not chosen yet. It is one setting, `UNDERCROFT_DOMAIN`, and nothing in the
  repository names it.
- **Why it is tight:** the bulk datasets are 11 GB in PostGIS, and reloading one stages a
  second copy of its table before the swap. [Disk](#disk) has the numbers and the guards.

## Layout

```text
                 :80, :443                         internal network "db"
  client ──► nginx (TLS, per-IP limits) ──► api :8080 ──► postgis (no published port)
                                               │
              127.0.0.1:9090 (host only) ◄─────┘ /metrics
```

| Where | What |
| --- | --- |
| `/opt/undercroft` | A checkout of this repository at the release's tag. Only `deploy/` is used. |
| `/etc/undercroft/undercroft.env` | Settings and secrets. root:root, mode 600. Template: [`deploy/undercroft.env.example`](../deploy/undercroft.env.example). |
| `/var/lib/undercroft/data` | Bulk downloads during an ingest. Emptied after each successful load. |
| `/var/backups/undercroft` | Encrypted database dumps, 14 days. |
| Docker volume `undercroft-prod_pgdata` | PostGIS: bulk datasets, cache, API keys, saved reports. |
| Docker volume `undercroft-prod_acme` | nginx's ACME account key and certificates. |

| Service | Image | Memory cap | Notes |
| --- | --- | --- | --- |
| `nginx` | `nginx:1.30.9-alpine`, pinned by digest | 256 MB | TLS from Let's Encrypt with nginx's own ACME module, per-IP limits, proxy. |
| `api` | `ghcr.io/charles-niekirk/undercroft:<tag>@<digest>` | 1.5 GB | `serve`. API keys always required. |
| `postgis` | `postgis/postgis:17-3.5` | 3 GB | Only on the internal network. |
| `cli` (one-off) | the API image | 1 GB | `migrate`, `keys`, `ingest`. |
| `backup` (one-off) | `postgis/postgis:17-3.5` | 512 MB | `pg_dump` and `pg_restore`. |

Everything goes through [`deploy/bin/uc`](../deploy/bin/uc), which is `docker compose`
with the project, compose file and env file filled in. The env file is root-only, so run
it with `sudo`:

```bash
sudo /opt/undercroft/deploy/bin/uc ps
```

The rest of this page writes `uc` for `sudo /opt/undercroft/deploy/bin/uc`.

**Never run `uc down -v`.** It deletes the database volume, and with it 11 GB of loaded
data and every API key.

### Why nginx

The roadmap needs per-IP rate limiting at the edge. nginx has it built in
(`limit_req`, `limit_conn`), and the official nginx image ships nginx's own ACME module
(`ngx_http_acme_module`, first-party; checked in `nginx:1.30.9-alpine`), so one stock image gives both
automatic TLS and the limits. Caddy has automatic TLS but no rate limiting without a
third-party plugin and a custom build, which we would have to vet and rebuild for every
Caddy release.

What the edge does ([`deploy/nginx`](../deploy/nginx)):

- **Per-IP limits:** 10 requests a second, bursts of 20, and 20 open connections per
  client address (`UNDERCROFT_EDGE_*`). Past them, a 429 `rate-limited` problem with
  `Retry-After: 1`. This is what stops one address from flooding the API with junk keys,
  each of which costs an Argon2id check (ARCHITECTURE.md, "API keys"). The API's own
  limit is per key, behind it.
- **Client address:** nginx limits by the TCP peer address, which a client cannot forge.
  It overwrites `X-Forwarded-For` and `X-Real-IP` with that address, so a client's own
  header never reaches the API. (The API does not use or log the address today.)
- **Timeouts:** nginx waits for the API for its request limit
  (`UNDERCROFT_REQUEST_TIMEOUT_SECS`, 15 s by default) plus 10 s, so the API always gives
  its own answer first. [`entrypoint.d/19-undercroft.envsh`](../deploy/nginx/entrypoint.d/19-undercroft.envsh)
  works this out when nginx starts, so change the limit in the env file and run
  `uc up -d api nginx`.
- **SSE:** `/v1/report/stream` is proxied with buffering off. The API sends a keep-alive
  every 3 s, finishes within its request limit, and sends `X-Accel-Buffering: no` as
  well.
- **API down:** when nginx cannot reach the API (a deploy recreating it) it answers 503
  `not-ready` with `Retry-After: 5`, and 504 `timeout` when the API is too slow, both as
  problem+json. The API's own 503s and 504s pass through as they are.
- **Closed:** `/metrics` answers 404; requests for any other host name are dropped; port
  80 only answers ACME challenges and redirects to HTTPS.

## Provisioning

From a fresh Debian 13 server with Docker, SSH and the firewall already set up.

1. **DNS.** Point an A record for the API's domain at the server. Leave out AAAA:
   the containers listen on IPv4 only.

2. **Packages.** `git` for the checkout, `age` and `rsync` for backups, `openssl` for
   the certificate check. `flock` and `df` are already there.

   ```bash
   sudo apt-get update && sudo apt-get install -y git age rsync openssl
   ```

3. **Docker log rotation and journal size.** Containers rotate their logs through
   compose already; this covers anything else.

   ```bash
   sudo git clone https://github.com/charles-niekirk/undercroft.git /opt/undercroft
   sudo git -C /opt/undercroft checkout v0.1.0        # the release to run
   sudo install -m 644 /opt/undercroft/deploy/host/daemon.json /etc/docker/daemon.json
   sudo systemctl restart docker
   sudo install -D -m 644 /opt/undercroft/deploy/host/journald-undercroft.conf \
       /etc/systemd/journald.conf.d/undercroft.conf
   sudo systemctl restart systemd-journald
   ```

   If `/etc/docker/daemon.json` already existed, merge the two by hand instead.

4. **Directories.** The data directory belongs to the image's non-root user (65532).

   ```bash
   sudo install -d -m 700 -o 65532 -g 65532 /var/lib/undercroft/data
   sudo install -d -m 700 /var/backups/undercroft /etc/undercroft
   ```

5. **Settings and secrets.** Copy the template, then fill it in with `sudoedit`:

   ```bash
   sudo install -m 600 -o root -g root /opt/undercroft/deploy/undercroft.env.example \
       /etc/undercroft/undercroft.env
   openssl rand -hex 32          # paste as POSTGRES_PASSWORD
   sudoedit /etc/undercroft/undercroft.env
   ```

   Set at least `UNDERCROFT_IMAGE` (from the release workflow's summary, as
   `<image>:<tag>@sha256:<digest>`), `UNDERCROFT_DOMAIN`, `UNDERCROFT_ACME_EMAIL` and
   `POSTGRES_PASSWORD`. For the first start, set `UNDERCROFT_ACME_DIRECTORY` to Let's
   Encrypt **staging** (the URL is in the template), so a mistake does not run into the
   production rate limits. Add the EPC token and Ofcom key, or those sources answer
   `NOT_CONFIGURED`.

6. **Image access.** The first release publishes the package to GHCR. If it is private
   (check GitHub → the repository → Packages → undercroft → Package settings), either
   make it public, or log the server in with a token that has `read:packages` only:
   `sudo docker login ghcr.io -u <github user>`.

7. **Start.**

   ```bash
   uc pull
   uc up -d postgis
   uc run --rm cli migrate
   uc up -d
   curl -k https://<domain>/healthz      # -k while the certificate is from staging
   curl -k https://<domain>/readyz
   ```

   nginx asks Let's Encrypt for a certificate within a minute of starting;
   `uc logs nginx` shows progress.

8. **Switch to the production certificate.** Clear `UNDERCROFT_ACME_DIRECTORY` (unset is
   production), then start nginx with fresh ACME state:

   ```bash
   uc rm --stop --force nginx
   sudo docker volume rm undercroft-prod_acme
   uc up -d nginx
   curl https://<domain>/readyz          # no -k: a trusted certificate
   ```

9. **Timers.** Install the units and start the stack at boot:

   ```bash
   sudo cp /opt/undercroft/deploy/systemd/* /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now undercroft.service undercroft-refresh.timer \
       undercroft-backup.timer undercroft-prune.timer undercroft-disk-check.timer \
       undercroft-cert-check.timer
   systemctl list-timers 'undercroft*'
   ```

10. **Load the bulk datasets** (one at a time: about 3.5 GB of downloads, and some tens of
    minutes of loading). `refresh` loads every dataset that was never loaded. Start it
    as its unit, so it keeps going when you log out and logs to the journal, and follow
    it:

    ```bash
    sudo systemctl start --no-block undercroft-refresh
    journalctl -fu undercroft-refresh            # Ctrl-C stops following, not the load
    systemctl is-active undercroft-refresh       # "inactive" when done, "failed" if not
    ```

11. **Backups:** set them up as in [Backups](#backups), and run one.

12. **API keys:** create the first one ([API keys](#api-keys)).

13. Work through the [launch checklist](#launch-checklist).

## API keys

```bash
uc run --rm cli keys create --name "<client>"     # prints the key once
uc run --rm cli keys create --name "<client>" --rate-per-minute 300
uc run --rm cli keys list
uc run --rm cli keys revoke <public id>
```

Hand the key over through a secret channel. The server keeps only a hash, so a lost key
is replaced (create a new one, revoke the old), never recovered. Each key may hold 1,000
unexpired saved reports (`UNDERCROFT_SAVED_REPORTS_PER_KEY`).

## Deploy, upgrade and rollback

A release is a `v*` tag. The [release workflow](../.github/workflows/release.yml)
publishes `ghcr.io/charles-niekirk/undercroft:<tag>` and `:sha-<commit>` for amd64, and
prints the line to pin in its summary. There is no `latest`, and a tag on a commit that
is not on `main` publishes nothing. Releasing:

```bash
# on a workstation, on main; the tag must equal [workspace.package] version in Cargo.toml
git switch main && git pull --ff-only
git tag v0.1.0 && git push origin v0.1.0
```

**Upgrade** the server to it:

```bash
cd /opt/undercroft
old=$(sudo git describe --tags) new=v0.2.0
sudo git fetch --tags
sudo git diff --stat "$old" "$new" -- deploy/              # what changes on the host
sudo git checkout "$new"                                   # deploy/ files of that release
sudoedit /etc/undercroft/undercroft.env                    # UNDERCROFT_IMAGE=...:v0.2.0@sha256:...
uc pull api
uc run --rm cli migrate
uc up -d                                                   # recreates what changed
# nginx reads its files only when it starts, and compose does not see them change
sudo git diff --quiet "$old" "$new" -- deploy/nginx || uc up -d --force-recreate nginx
sudo cp deploy/systemd/* /etc/systemd/system/ && sudo systemctl daemon-reload
sudo systemctl enable --now $(basename -a deploy/systemd/*.timer)   # timers new in this release
systemctl list-timers 'undercroft*'
curl -s https://<domain>/openapi.json | grep -o '"version":"[^"]*"' | head -n1
```

Keep the old `UNDERCROFT_IMAGE` line as a comment in the env file, for rollback. The API
runs as one container, so recreating it drops connections for a few seconds; open report
streams get 20 s to finish. Recreating nginx drops every connection for a second or two.

**Roll back** by pinning the previous image again, without migrating:

```bash
cd /opt/undercroft
old=$(sudo git describe --tags) new=v0.1.0
sudo git checkout "$new"
sudoedit /etc/undercroft/undercroft.env                    # the previous UNDERCROFT_IMAGE
uc up -d                                                   # the API, and whatever else compose.yaml changed
sudo git diff --quiet "$old" "$new" -- deploy/nginx || uc up -d --force-recreate nginx
sudo cp deploy/systemd/* /etc/systemd/system/ && sudo systemctl daemon-reload
```

A timer the older release does not have stays installed; disable it if its script is gone
(`systemctl --failed` will show it).

Migrations only go forward. The rollback rule:

- **An older image runs against a newer schema** as long as the newer migrations only
  added things (tables, columns with defaults, indexes), which is the rule for this
  repository's migrations. `serve`, `keys` and `ingest` (so the refresh timer) all
  accept migrations they do not know.
- **Never run `cli migrate` with the older image.** sqlx refuses a database that has
  migrations it does not know, and there is nothing for it to do anyway.
- **A migration that is not additive** (a dropped or renamed column) must say so in its
  release notes. Rolling back past one means restoring from a backup.

### Upgrade nginx

nginx is pinned in [`deploy/compose.yaml`](../deploy/compose.yaml) by its full version
and the digest of its multi-arch index, so a host never pulls a different build than the
one checked. To move it, in a pull request:

```bash
docker buildx imagetools inspect nginx:1.30.10-alpine   # the new patch release: "Digest:" line
```

1. Put the tag and that digest in `image:`, and in this page's Layout table.
2. Check the config against it, offline, from the repository root (`$IMAGE` is the new
   `image:` value):

   ```bash
   docker run --rm --platform linux/amd64 -v /var/cache/nginx/acme \
     -e UNDERCROFT_DOMAIN=api.example.test -e UNDERCROFT_ACME_EMAIL=ops@example.test \
     -e UNDERCROFT_ACME_DIRECTORY=https://acme-staging-v02.api.letsencrypt.org/directory \
     -e UNDERCROFT_EDGE_RATE=10r/s -e UNDERCROFT_EDGE_BURST=20 -e UNDERCROFT_EDGE_CONNECTIONS=20 \
     -e NGINX_ENVSUBST_FILTER='^UNDERCROFT_' -e NGINX_ENVSUBST_OUTPUT_DIR=/etc/nginx/undercroft.d \
     -v "$PWD/deploy/nginx/nginx.conf:/etc/nginx/nginx.conf:ro" \
     -v "$PWD/deploy/nginx/templates:/etc/nginx/templates:ro" \
     -v "$PWD/deploy/nginx/entrypoint.d/19-undercroft.envsh:/docker-entrypoint.d/19-undercroft.envsh:ro" \
     "$IMAGE" /docker-entrypoint.sh nginx -t
   ```

3. Read the release's changes for the ACME module and `limit_req`.

A new minor line (1.31) is the same, plus a read of its changelog for anything that
changes the templates. Once released, the server picks it up on the next upgrade (`uc up
-d` recreates nginx because its image changed).

## Migrations

`uc run --rm cli migrate` applies whatever the image's binary has that the database
lacks, under sqlx's advisory lock. It is the only thing that migrates: `serve` does not
(`UNDERCROFT_MIGRATE_ON_START=false`), and `keys` and `ingest` only check that every
migration they need is applied. They refuse to run on a database that lacks one, and
accept migrations from a newer release, so they keep working after a rollback.

## Bulk datasets

| Dataset | Tables | Loaded size | Download | Refreshed |
| --- | --- | --- | --- | --- |
| `os-open-uprn` | `os_open_uprn` | 4.9 GB | 0.6 GB zip | every 6 weeks |
| `onsud` | `onsud` | 3.6 GB | 1.1 GB zip | every 6 weeks |
| `police-archive` | `police_crimes`, `police_area_months`, `police_lsoa_crime` | 2.5 GB | 1.7 GB zip | monthly |
| `imd`, `wimd` | `imd`, `wimd` | small | 10 MB | yearly |
| `radon` | `radon_grid` | small | 7 MB | yearly |

Rows are read straight out of the zip, so nothing is unpacked to disk.

**Scheduled:** `undercroft-refresh.timer` runs [`deploy/bin/refresh`](../deploy/bin/refresh)
every Sunday at about 03:30 UTC. It loads each dataset whose last load
(`datasets.loaded_at`) is older than its period, one after another. If the publisher has
nothing new yet, the run changes nothing and the dataset is tried again the next week.

**By hand:**

```bash
sudo /opt/undercroft/deploy/bin/refresh --dry-run       # what is due
sudo /opt/undercroft/deploy/bin/ingest onsud            # one dataset now
sudo /opt/undercroft/deploy/bin/ingest onsud --force    # reload a release already loaded
sudo systemctl start undercroft-ingest@onsud            # the same, logged to the journal
journalctl -u undercroft-refresh -u 'undercroft-ingest@*' --since -7d
uc exec postgis psql -U undercroft -c 'SELECT name, version, loaded_at, row_count FROM datasets'
```

What [`deploy/bin/ingest`](../deploy/bin/ingest) adds around `undercroft ingest`:

1. **One at a time.** A host-wide lock (`/run/lock/undercroft-ingest.lock`); a second run
   waits for the first. The ingest crate also locks each dataset's download directory.
2. **Pre-flight.** It refuses to start unless the disk has room for the load's peak (see
   [Disk](#disk)). Nothing is downloaded or written when it refuses.
3. **Memory.** The load runs in a one-off container capped at 1 GB.
4. **Clean-up.** After a successful load it deletes the dataset's download.

What the ingest crate does on its own, so the wrapper need not:

- **Failure:** the load is one transaction. If it fails, it rolls back: the staging table
  and its indexes are dropped with it, and the live table is untouched. A download that
  was cut short is never left behind. A complete download is kept after a failed load,
  so a retry reuses it once it verifies again; delete `/var/lib/undercroft/data/<dataset>`
  to free it.
- **Guards:** a release older than the live one, or with under 90% of its rows (OS Open
  UPRN, ONSUD), is refused without `--force`. The swap waits at most 3 × 5 s for readers.
- **After success** the crate keeps the newest download for a rerun; the wrapper deletes
  it.

## Disk

### Budget (50 GB)

Measured on the December 2026 releases. "Peak" is during a reload of OS Open UPRN, the
largest table.

| | Steady | Peak |
| --- | --- | --- |
| Debian 13 and Docker Engine | 3 GB | 3 GB |
| Images: PostGIS 0.9 GB, nginx 0.1 GB, API about 0.1 GB (two or three releases) | 1.3 GB | 1.3 GB |
| Bulk tables (`os_open_uprn` 4.9, `onsud` 3.6, `police_*` 2.5, the rest small) | 11 GB | 11 GB |
| `cache_entries` and `saved_reports` (about 50–150 MB per API key at the cap) | 1–2 GB | 1–2 GB |
| WAL (`max_wal_size=1GB`) | 1 GB | 1 GB |
| Logs: containers (3 × 10 MB each), journal (500 MB cap) | 0.7 GB | 0.7 GB |
| Local encrypted dumps (14 days) | < 0.5 GB | < 0.5 GB |
| Staging copy of the table being replaced | | 4.9 GB |
| Index build sort files | | about 2 GB |
| The download | | 0.6 GB |
| **Total** | **about 20 GB** | **about 27 GB** |

So the peak leaves about 20 GB free, less ext4's 5% reserve. ONSUD's reload peaks lower
(3.6 GB staged, 1.1 GB download) and the police archive's lower still. Two things keep the
peak down:

- **`wal_level=minimal`.** The staging table is created in the load's own transaction,
  so with `minimal` its `COPY` and index builds skip the WAL: they are written once, not
  twice, and `pg_wal` stays near its 1 GB. There are no replicas and backups are
  `pg_dump`, so nothing needs a fuller WAL.
- **One load at a time,** and downloads deleted after each.

### Guards

- **Pre-flight** in `deploy/bin/ingest`. A load needs free space for 1.25 × the table
  (the staged copy, with room for growth) + 0.4 × the table (index sort files) + the
  download + `UNDERCROFT_DISK_RESERVE_GB` (default 5). The table's size is the larger of
  the live tables' size and the size in the script. For OS Open UPRN that is about
  14 GB free.
- **`temp_file_limit=8GB`** in PostGIS, so no single query can fill the disk with sort
  files.
- **`disk-check`** runs hourly and fails below `UNDERCROFT_DISK_MIN_FREE_GB` (default 15),
  which shows in `systemctl --failed`:

  ```bash
  sudo /opt/undercroft/deploy/bin/disk-check
  systemctl --failed
  ```

- **Images:** `undercroft-prune.timer` deletes unused images built over two weeks ago,
  weekly.
- **Logs:** rotated by Docker (json-file, 3 × 10 MB per container) and by journald (500 MB).

### Freeing space

```bash
df -h /var/lib/docker
sudo docker system df
sudo du -sh /var/lib/undercroft/data/* /var/backups/undercroft
uc exec postgis psql -U undercroft -c "SELECT relname, pg_size_pretty(pg_total_relation_size(oid))
  FROM pg_class WHERE relkind = 'r' ORDER BY pg_total_relation_size(oid) DESC LIMIT 10"
```

In order: a download left by a failed load (`/var/lib/undercroft/data/<dataset>`), unused
images (`sudo docker image prune -a`), old local dumps. `cache_entries` shrinks by itself
as the hourly purge deletes expired rows and autovacuum reuses the space.

If PostGIS was killed in the middle of a load (out of memory, a crash), the files of the
staging table it was writing can be left behind: Postgres does not delete a crashed
transaction's new files. If the volume is much larger than `pg_database_size` says, that
is why; see [Follow-ups](#follow-ups).

## Memory

8 GB, shared. Each container has a cap, so a runaway ingest is killed before it can starve
the API or the database:

| | Cap | Notes |
| --- | --- | --- |
| PostGIS | 3 GB | `shared_buffers=1GB`, `effective_cache_size=3GB`, `work_mem=16MB`, `maintenance_work_mem=256MB` (the ingest sets the same per load), `autovacuum_work_mem=64MB`, `max_connections=40`. |
| API | 1.5 GB | The two in-process caches are bounded by bytes, not entries: the L1 holds up to 96 MiB of upstream payloads as JSON (a decoded `serde_json::Value` is about 3–4× that, so ~400 MB) and the report cache 64 MiB of reports as JSON (a full report is 20–40 KB). Key checks hash with Argon2id at 19 MiB each, at most one per two vCPUs at once. That leaves the rest for requests in flight. |
| One-off `cli` (ingest) | 1 GB | |
| nginx | 256 MB | |
| `backup` | 512 MB | |

All of them at once come to about 6.3 GB, which leaves the kernel, Docker and the page
cache about 1.7 GB. The settings are in [`deploy/compose.yaml`](../deploy/compose.yaml).

## Backups

The bulk datasets can be loaded again, and `cache_entries` is a cache, so neither is
backed up. [`deploy/bin/backup`](../deploy/bin/backup) runs daily
(`undercroft-backup.timer`, about 02:15 UTC) and dumps, as data only:

| Table | Why |
| --- | --- |
| `api_keys` | Clients' keys (hashes only). Lost keys mean every client needs a new one. |
| `saved_reports` | Snapshots clients have shared links to. |
| `datasets` | Which release of each bulk dataset is loaded, with its attribution. |
| `_sqlx_migrations` | Which migrations the dump's schema had, checked on restore. |

The dump is encrypted with [age](https://age-encryption.org) to a public key whose
private half is never on the server, kept 14 days locally, and copied off the box with
rsync over SSH. Any SSH host you control will do: another server, a NAS, a storage box.

**Set up:**

1. On your own machine (not the server), make the key pair, and keep `backup-key.txt`
   somewhere safe and offline. Without it, no backup can be read.

   ```bash
   age-keygen -o backup-key.txt      # prints the public key, age1...
   ```

2. On the server, an SSH key for the copy:

   ```bash
   sudo ssh-keygen -t ed25519 -N '' -C undercroft-backup -f /etc/undercroft/backup_ed25519
   sudo cat /etc/undercroft/backup_ed25519.pub
   ```

   On the backup host, add it to the receiving user's `authorized_keys`, restricted to
   one directory, for example:
   `restrict,command="rrsync -wo -no-del -no-overwrite /srv/undercroft" ssh-ed25519 AAAA... undercroft-backup`.
   (Write only: a compromised server can neither read, delete nor replace the copies.)
   Then accept the backup host's key once: `sudo ssh -i /etc/undercroft/backup_ed25519 <user>@<host>`.

3. In the env file: `UNDERCROFT_BACKUP_AGE_RECIPIENT=age1...` and
   `UNDERCROFT_BACKUP_RSYNC_TARGET=<user>@<host>:` (a path, if not restricted by
   `rrsync`).

4. Run one, and check it arrived:

   ```bash
   sudo systemctl start undercroft-backup
   journalctl -u undercroft-backup -n 20
   ```

The run fails (and shows in `systemctl --failed`) if no recipient is set, or if the
copy did not leave the box. The unencrypted dump is deleted however the run ends.

**Retention off the box is the backup host's job.** The server only ever adds files
there (`rrsync -wo -no-del -no-overwrite` above). Saved reports hold EPC data, which is
personal data, and expire within 30 days, so keep the copies no longer than about 30
days (DATA-LICENCES.md, "Privacy"). On the backup host, for example, a daily cron job:

```bash
find /srv/undercroft -name 'undercroft-*.dump.age' -mtime +30 -delete
```

## Restore

On a new server after a loss, or into empty tables:

1. Provision as above up to step 7, and run `uc run --rm cli migrate`.
2. Decrypt a dump on your own machine and copy it over:

   ```bash
   age --decrypt -i backup-key.txt -o undercroft-<stamp>.dump undercroft-<stamp>.dump.age
   scp undercroft-<stamp>.dump <server>:/tmp/
   sudo install -m 600 /tmp/undercroft-<stamp>.dump /var/backups/undercroft/ && rm /tmp/undercroft-<stamp>.dump
   ```

3. Restore the keys and saved reports:

   ```bash
   sudo /opt/undercroft/deploy/bin/restore undercroft-<stamp>.dump
   ```

   [`deploy/bin/restore`](../deploy/bin/restore) checks that the image has every
   migration the dump had, refuses tables that already have rows, restores both in one
   transaction, moves the key id sequence past the restored ids, and deletes saved
   reports that expired meanwhile.

4. Load the bulk datasets, as in [Provisioning](#provisioning) step 10:
   `sudo systemctl start --no-block undercroft-refresh`.
5. Delete the plain dump: `sudo rm /var/backups/undercroft/undercroft-<stamp>.dump`.

The dump's `datasets` rows are not restored. They describe the bulk tables, which live in
the same database and are lost with it, so restored rows would only make `ingest` think
each release is already loaded and skip it. To see which releases the old server had
(for its attributions, say), list them from the plain dump:

```bash
uc run --rm --no-TTY backup pg_restore --data-only --table=datasets --file=- /backups/undercroft-<stamp>.dump
```

## Certificates

nginx's ACME module gets the certificate on first start and renews it in the window Let's
Encrypt suggests, about a third of its lifetime before expiry (30 days for today's
90-day certificates). Let's Encrypt has sent no expiry emails since 2025, so
[`deploy/bin/cert-check`](../deploy/bin/cert-check) is the warning: it runs daily
(`undercroft-cert-check.timer`, about 06:00 UTC), asks this host's nginx for the
domain's certificate, and fails, showing in `systemctl --failed`, when it expires within
`UNDERCROFT_CERT_MIN_DAYS` (default 21) or none is served.

```bash
sudo /opt/undercroft/deploy/bin/cert-check
uc logs nginx 2>&1 | grep -i acme       # why a renewal failed
```

If Let's Encrypt shortens the lifetimes it issues, renewals start nearer expiry: keep
`UNDERCROFT_CERT_MIN_DAYS` below a third of the lifetime, or the check fails while
renewal is still on schedule.

## Secrets

All of them live in `/etc/undercroft/undercroft.env` (root:root, 600), never in the
repository, and each container is given only the ones it uses. `uc config` prints them, so
do not paste its output anywhere.

| Secret | Rotate |
| --- | --- |
| `POSTGRES_PASSWORD` | `uc exec postgis psql -U undercroft -d undercroft`, then `\password undercroft` (so it is not in shell history). Put the same value in the env file, then `uc up -d`. |
| `UNDERCROFT_EPC_TOKEN`, `UNDERCROFT_OFCOM_KEY` | Issue a new one with the provider, edit the env file, `uc up -d api`. |
| Client API keys | `keys create` a new one, hand it over, then `keys revoke` the old one. |
| ACME account key | `uc rm --stop --force nginx`, `sudo docker volume rm undercroft-prod_acme`, `uc up -d nginx`. |
| Backup SSH key | Make a new one as in [Backups](#backups), swap it in `authorized_keys`. |
| Backup age key | Make a new pair, set the new recipient. Keep the old private key until the dumps made with it have aged out. |
| GHCR token (if the package is private) | `sudo docker login ghcr.io` with a new `read:packages` token. |

## Logs and metrics

```bash
uc logs -f --since 10m api        # JSON lines: route templates, never queries or keys
uc logs -f nginx                  # access log (JSON), and warnings
uc logs postgis
journalctl -u 'undercroft*' --since today   # timers: ingest, refresh, backup, disk and cert checks
systemctl list-timers 'undercroft*'
systemctl --failed
```

Container logs are under `/var/lib/docker/containers/` and rotate at 3 × 10 MB each, so
they reach back hours to days, not weeks.

**What they hold.** The API logs route templates, request ids and statuses, never a query
string or an API key (DATA-LICENCES.md, "What the service logs"). nginx's access log has
the client's IP address, the method, the route with postcodes and saved report ids
replaced by `{postcode}` and `{id}`, status and timings. nginx's error log holds its own
events at `warn` (start-up, configuration, certificate renewals). An error about a
request quotes the whole request line, with a postcode in the query string or a saved
report's id in the path, so the locations that proxy to the API log only `crit`, which
no request causes: an unreachable or slow API shows in the access log's status and
`upstream_secs`, not in the error log.

**Metrics.** Prometheus `/metrics` is on the API's own listener, published only to the
server's loopback:

```bash
curl -s http://127.0.0.1:9090/metrics | grep undercroft_reports_total
ssh -N -L 9090:127.0.0.1:9090 <server>    # from your machine, for a Prometheus there
```

It answers 404 through nginx and is never published beyond the server. The metric list is
in ARCHITECTURE.md, "Observability". **Traces** go to an OTLP collector when
`UNDERCROFT_OTEL_ENDPOINT` is set.

## Launch checklist

Before the API is offered to anyone else.

**Owner decisions** from [DATA-LICENCES.md](DATA-LICENCES.md#before-launch-owner-decisions).
None is resolved yet:

- [ ] 1. EPC addresses used to match price paid sales (3.6): the accepted risk, revisited.
- [ ] 2. EA historic landfill: confirm or renew the one-year Conditional Licence (4.4).
- [ ] 3. Coal Authority Low Risk Area: confirm its licence (4.2).
- [ ] 4. SEPA flood maps: confirm the service's OGL covers what Undercroft serves (4.6).
- [ ] 5. PlanIt and the London Planning Datahub: get terms before switching either on
      (both stay `false` in the env file until then) (4.1).
- [ ] 6. PlanIt's request for a contact email in the User-Agent (4.1).
- [ ] 7. Whether saved reports may hold Ofcom cards, and for how long (5.3).
- [ ] 8. Saved reports holding PlanIt or Datahub cards (5.3).
- [ ] The address picker's use of EPC addresses (3.3), and Royal Mail's terms for Price
      Paid addresses (3.6), flagged in DATA-LICENCES.md.
- [ ] Being a data controller for EPC data: lawful basis, privacy notice, how a person
      asks about their data (DATA-LICENCES.md, "Privacy").

**Operations:**

- [ ] The domain is chosen and its A record points at the server.
- [ ] Let's Encrypt: you have read its Subscriber Agreement. The nginx config accepts it
      (`accept_terms_of_service`) when the stack is deployed.
- [ ] The certificate is from production, not staging (`curl https://<domain>/readyz`
      without `-k`).
- [ ] `curl https://<domain>/metrics` answers 404, and nothing answers on 5432 or 9090
      from outside (`nc -zv <server> 5432 9090` from another machine fails).
- [ ] API keys are required: `curl https://<domain>/v1/sources` answers 401.
- [ ] Every bulk dataset is loaded (`SELECT name, version FROM datasets`), and a
      `?uprn=` report is at `BUILDING_UPRN`.
- [ ] The EPC token and Ofcom key are set, and their cards are not `NOT_CONFIGURED`.
- [ ] A backup has run, arrived off the box, and been restored once on a scratch machine.
- [ ] `systemctl list-timers 'undercroft*'` shows all five timers, and
      `systemctl --failed` is empty.
- [ ] `sudo /opt/undercroft/deploy/bin/cert-check` prints the certificate's expiry, more
      than 21 days away.
- [ ] nginx's access log shows clients' real addresses, not Docker's gateway
      (172.x.x.x). If it shows the gateway, set `"userland-proxy": false` in
      `/etc/docker/daemon.json` and restart Docker, or the per-IP limits apply to
      everyone at once.
- [ ] The edge limits suit the first clients: one that calls from a single server needs
      `UNDERCROFT_EDGE_*` raised.

## Follow-ups

Noted in PR 5.5, not done there:

- **Download before version check.** `undercroft ingest` learns a release's version from the
  archive, so a weekly refresh that finds no new release still downloads it (up to
  1.7 GB) to find out. Checking the publisher's listed version against `datasets` first
  would save that.
- **Orphaned files after a crashed load.** If PostGIS dies in the middle of a load, the
  staging table's files are left on disk. A check comparing the volume's size with
  `pg_database_size` would show it; today it is a manual check.
- **Alerts.** A failed timer (disk, certificate, backup, refresh) is visible in `systemctl --failed`
  and the journal, but nothing notifies anyone. An `OnFailure=` unit that sends a message
  is the natural next step once there is somewhere to send it.
