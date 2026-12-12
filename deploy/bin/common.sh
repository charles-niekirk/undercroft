# Shared by the scripts in deploy/bin. Source it; do not run it.
# shellcheck shell=bash
# The variables below are used by the scripts that source this file.
# shellcheck disable=SC2034

bin_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
uc="$bin_dir/uc"

# Host directories, as deploy/compose.yaml mounts them: the ingest's downloads
# (/data in `cli`) and the database dumps (/backups in `backup`).
data_dir=/var/lib/undercroft/data
backup_dir=/var/backups/undercroft
# One ingest at a time on this host, whatever started it.
ingest_lock=${UNDERCROFT_INGEST_LOCK:-/run/lock/undercroft-ingest.lock}

GB=$((1024 * 1024 * 1024))

log() {
    echo "$(basename -- "$0"): $*" >&2
}

die() {
    log "$*"
    exit 1
}

# Reads one setting from the env file without sourcing it (it is not shell).
setting() {
    local name=$1 default=${2-} env_file=${UNDERCROFT_ENV_FILE:-/etc/undercroft/undercroft.env}
    local value
    value=$(sed -n "s/^${name}=//p" "$env_file" | tail -n 1)
    value=${value%\"}
    value=${value#\"}
    echo "${value:-$default}"
}

# Free bytes on the filesystem holding `path`.
free_bytes() {
    df --output=avail -B1 "$1" | tail -n 1 | tr -d ' '
}

# Docker's data root: the volumes (PostGIS) and the images live there.
docker_root() {
    docker info --format '{{.DockerRootDir}}'
}

# Runs `sql` in the database and prints the result, unaligned. Stdin is
# closed, so it cannot eat the input of a loop it is called in.
psql_value() {
    "$uc" exec -T postgis psql -U undercroft -d undercroft -v ON_ERROR_STOP=1 -tAc "$1" </dev/null
}

gib() {
    awk -v b="$1" 'BEGIN { printf "%.1f GiB", b / 1073741824 }'
}
