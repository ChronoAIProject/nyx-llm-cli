#!/bin/sh
# The image contains the candidate source. No host directories or credentials are mounted.
set -eu
cd "$(dirname "$0")/.."
image=$(docker build --quiet .)
docker run --rm --network none --cap-drop ALL --security-opt no-new-privileges \
    --read-only --tmpfs /tmp:rw,exec,nosuid,nodev \
    --tmpfs /home/tester:rw,nosuid,nodev,uid=10001,gid=10001,mode=0700 \
    "$image"
