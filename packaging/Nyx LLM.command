#!/bin/sh
set -eu
umask 077
program_dir=$(CDPATH= cd -P "$(dirname "$0")" && pwd)
state_dir=${NYX_LLM_STATE_DIR-"$HOME/.config/nyx-llm-cli"}
case "$state_dir" in
    /*) ;;
    *) echo 'NYX_LLM_STATE_DIR must be an absolute path.' >&2; exit 1 ;;
esac
workspace="$state_dir/rust-v1/workspace"
mkdir -p "$workspace"
cd "$workspace"
exec "$program_dir/nyx-llm" "$@"
