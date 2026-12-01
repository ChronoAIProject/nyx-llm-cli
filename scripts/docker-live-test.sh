#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
image=$(docker build --target live --quiet .)
exec docker run --rm --network bridge --cap-drop ALL --security-opt no-new-privileges \
    --read-only --tmpfs /tmp:rw,exec,nosuid,nodev \
    --volume /home/tester "$image"
