#!/bin/sh
# Optional online check. It only runs inside a disposable container and never
# mounts the caller's home directory or passes a caller token.
set -eu
cd "$(dirname "$0")/.."
image="nyx-llm-cli-live:$$"
cleanup() { docker image rm "$image" >/dev/null 2>&1 || true; }
trap cleanup EXIT INT TERM

docker build --pull --tag "$image" .
docker run --rm --network bridge --cap-drop ALL --security-opt no-new-privileges \
  --tmpfs /tmp:rw,exec,nosuid,nodev \
  --tmpfs /home/tester/.cache:rw,nosuid,nodev,uid=10001,gid=10001,mode=0700 \
  --env PATH=/home/tester/.local/bin:/usr/local/bin:/usr/bin:/bin \
  "$image" sh -eu -c '
    for tool in codex claude agy; do
      timeout 180 ./nyx-llm install "$tool"
      timeout 30 "$(command -v "$tool")" --version
      timeout 180 ./nyx-llm install "$tool"
      timeout 180 ./nyx-llm update "$tool"
      timeout 30 "$tool" --version
      timeout 180 python tests/vendor_requests.py "$tool"
    done
  '
