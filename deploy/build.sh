#!/bin/sh
# Builds Hangar's images for this computer's architecture, for a registry of yours: deploy/build.sh registry.example.com/hangar [VERSION]
#
# They are named registry.example.com/hangar/server:VERSION and .../bay:VERSION. With PUSH=1, they are pushed too.
set -eu
registry=$1
version=${2:-latest}
architecture=$(docker version --format '{{.Server.Arch}}' | sed 's/arm64/aarch64/; s/amd64/x86_64/')
cd "$(dirname "$0")/.."
[ -e "target/kernel/$architecture/kernel" ] || kernel/build.sh "$architecture"
for image in server bay; do
    docker build --file deploy/Dockerfile --target "$image" --build-context kernel=target/kernel --tag "$registry/$image:$version" .
    [ -z "${PUSH:-}" ] || docker push "$registry/$image:$version"
done
