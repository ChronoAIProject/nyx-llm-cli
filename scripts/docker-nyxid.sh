#!/bin/sh
set -eu
umask 077
sudo_docker=false
if [ "${1-}" = --sudo-docker ]; then
    sudo_docker=true
    shift
fi
case "$#:${1-}" in
    0:) input=/dev/null ;;
    1:--codex|1:--skill-goal) input=${CODEX_HOME:-"$HOME/.codex"}/config.toml ;;
    *) echo "Usage: sh scripts/docker-nyxid.sh [--sudo-docker] [--codex|--skill-goal]" >&2; exit 2 ;;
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
if [ "$sudo_docker" = true ]; then
    test "$endpoint" = unix:///var/run/docker.sock || {
        echo 'Passwordless Docker requires the local system socket.' >&2
        exit 1
    }
    # -k ignores cached credentials. -n refuses all password prompts.
    /usr/bin/sudo -n -k /usr/bin/docker --host "$endpoint" info >/dev/null
fi
project=nyx-local-$(openssl rand -hex 8)
NYXID_ADMIN_SETUP_SECRET=$(openssl rand -hex 32)
export NYXID_ADMIN_SETUP_SECRET
NYXID_FRONTEND_PORT=${NYXID_FRONTEND_PORT:-3000}
while curl -fsS --max-time 1 "http://127.0.0.1:$NYXID_FRONTEND_PORT/" >/dev/null 2>&1; do
    NYXID_FRONTEND_PORT=$((NYXID_FRONTEND_PORT + 1))
done
export NYXID_FRONTEND_PORT
NYXID_PUBLIC_ORIGIN=${NYXID_PUBLIC_ORIGIN:-http://127.0.0.1:$NYXID_FRONTEND_PORT}
export NYXID_PUBLIC_ORIGIN
compose() {
    set -- compose --env-file /dev/null -p "$project" -f compose.nyxid.yml "$@"
    if [ "$sudo_docker" = true ]; then
        /usr/bin/sudo -n -k --preserve-env=NYXID_ADMIN_SETUP_SECRET,NYXID_FRONTEND_PORT,NYXID_PUBLIC_ORIGIN \
            /usr/bin/docker --host "$endpoint" "$@"
    else
        docker "$@"
    fi
}
cleanup() {
    compose down --volumes --remove-orphans --rmi local || exit 1
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
compose build --quiet client
compose up -d --wait --wait-timeout 150 nyxid frontend
curl -fsS "$NYXID_PUBLIC_ORIGIN/login/agent-key" >/dev/null
compose run --no-deps --rm -T client "$@" <"$input"
