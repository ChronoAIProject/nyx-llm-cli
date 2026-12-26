#!/bin/sh
set -eu
umask 077
root=$(mktemp -d /workspace/run.XXXXXXXX)
export HOME="$root/home" CODEX_HOME="$root/home/.codex"
mkdir "$HOME" "$root/project"
cd "$root/project"
printf 'Fresh HOME=%s project=%s\n' "$HOME" "$PWD"
nyx-llm login --no-wait > /tmp/sign-in
nyx-llm login --no-wait > /tmp/continued
cmp /tmp/sign-in /tmp/continued
provision "$@"
unset NYXID_ADMIN_SETUP_SECRET
nyx-llm resume
id=$(cat /tmp/connection)
model=$(cat /tmp/model)
nyx-llm services codex > /tmp/services
test "$(cut -f1 /tmp/services)" = "$id"
nyx-llm configure codex --service "$id" --model "$model"
nyx-llm configure codex --service "$id" --model "$model-alternate" --yes
nyx-llm history codex > /tmp/history
test "$(cut -f3 /tmp/history)" = "$model"
nyx-llm restore codex "$(cut -f1 /tmp/history)" --yes
nyx-llm status > /tmp/status
grep -Fqx "  Model: $model" /tmp/status
echo "Service discovery, model selection and history passed"
if [ "${1-}" = --skill-goal ]; then
    provision run-goal </dev/null
elif [ "${1-}" = --codex ]; then
    start=$(date +%s%3N)
    if ! nyx-llm run codex exec --skip-git-repo-check --ephemeral --sandbox read-only \
        --output-last-message /tmp/answer 'Do not call tools. Reply with exactly NYX_LOCAL_OK' \
        </dev/null >/tmp/out 2>/tmp/err; then
        echo 'Codex request failed' >&2
        grep -Eo 'HTTP [1-5][0-9][0-9]|unexpected status [1-5][0-9][0-9]|[0-9]+ Unauthorized|[0-9]+ Forbidden|connection refused|timed out|invalid configuration|invalid_request_error' /tmp/err >&2 || true
        exit 1
    fi
    test "$(cat /tmp/answer)" = NYX_LOCAL_OK
    echo "Codex reply verified, n=1 elapsed=$(($(date +%s%3N) - start))ms"
fi
nyx-llm logout --yes > /tmp/logout
grep -Fqx "Signed out of NyxID for this app." /tmp/logout
status=0
nyx-llm services codex </dev/null >/tmp/after-logout 2>/tmp/logout-error || status=$?
if [ "$status" -ne 1 ] || [ -s /tmp/after-logout ] ||
    ! grep -Fq 'nyx-llm login' /tmp/logout-error || grep -Fiq 'os error' /tmp/logout-error; then
    echo "Expected a non-interactive login hint after sign-out (status=$status)" >&2
    exit 1
fi
echo 'Device sign-in, resume and sign-out passed'
