#!/bin/sh
# Builds the kernel of VM boxes, in Docker: kernel/build.sh [aarch64 | x86_64]
#
# The result is target/kernel/ARCHITECTURE/kernel, where the command looks for it, and beside it the options
# that it was built with. With CHECK=1 it only checks the options.
set -eu
architecture=${1:-$(uname -m | sed s/arm64/aarch64/)}
cd "$(dirname "$0")/.."
mkdir -p "target/kernel/$architecture"
docker build --quiet --tag hangar/kernel-build - < kernel/Dockerfile > /dev/null
exec docker run --rm \
    --volume "$PWD/kernel:/kernel:ro" \
    --volume "$PWD/target/kernel/$architecture:/out" \
    --env "CHECK=${CHECK:-}" \
    hangar/kernel-build sh /kernel/build-in-container.sh "$architecture"
