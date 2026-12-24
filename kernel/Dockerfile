# What build.sh builds the kernel with, and its source.
FROM debian:trixie-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends \
    bc bison ca-certificates cpio curl dwarves flex gcc gcc-aarch64-linux-gnu gcc-x86-64-linux-gnu \
    libc6-dev libelf-dev libssl-dev make patch python3-minimal rsync xz-utils zstd
ENV VERSION=7.3.11 HASH=8113b22d40f3b971283e134e5c666b3ad7f3874d9c1e9bbc0356ca3ff6cfc65e
RUN curl --fail --silent --show-error --location --output /linux.tar.xz \
        "https://cdn.kernel.org/pub/linux/kernel/v${VERSION%%.*}.x/linux-$VERSION.tar.xz" \
    && echo "$HASH  /linux.tar.xz" | sha256sum --check --quiet \
    && mkdir /linux && tar --extract --file /linux.tar.xz --directory /linux --strip-components 1 \
    && rm /linux.tar.xz
WORKDIR /linux
