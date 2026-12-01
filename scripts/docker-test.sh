#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
image=$(docker build --target offline --quiet .)
exec docker run --rm --network none --cap-drop ALL --security-opt no-new-privileges \
    --read-only --tmpfs /tmp:rw,exec,nosuid,nodev \
    --tmpfs /home/tester:rw,nosuid,nodev,uid=10001,gid=10001,mode=0700 "$image"
