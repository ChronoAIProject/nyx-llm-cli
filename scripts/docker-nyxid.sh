#!/bin/sh
set -eu
umask 077
case "$#:${1-}" in
    0:) input=/dev/null ;;
    1:--codex) input=${CODEX_HOME:-"$HOME/.codex"}/config.toml ;;
    *) echo "Usage: sh scripts/docker-nyxid.sh [--codex]" >&2; exit 2 ;;
esac
case "$input" in /*) ;; *) input=$PWD/$input ;; esac
test -r "$input" || { echo 'Cannot read Codex configuration' >&2; exit 1; }
cd "$(dirname "$0")/.."
endpoint=${DOCKER_HOST-}
if [ -n "${DOCKER_CONTEXT-}" ] || [ -z "$endpoint" ]; then
    endpoint=$(docker context inspect --format '{{.Endpoints.docker.Host}}')
fi
case "$endpoint" in
    unix://*) ;;
    *) echo 'A local Docker socket is required' >&2; exit 1 ;;
esac
project=nyx-local-$(openssl rand -hex 8)
NYXID_ADMIN_SETUP_SECRET=$(openssl rand -hex 32)
export NYXID_ADMIN_SETUP_SECRET
compose() {
    docker compose --env-file /dev/null -p "$project" -f compose.nyxid.yml "$@"
}
cleanup() {
    compose down --volumes --remove-orphans --rmi local || exit 1
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
compose build --quiet client
compose up -d --wait --wait-timeout 150 nyxid
compose run --no-deps --rm -T client "$@" <"$input"
