# Hangar's images. `deploy/build.sh` builds both, and the Compose file the first:
#
#   server   what people sign in to
#   bay      runs a bay in a pod, with Hangar's kernel from `kernel/build.sh`

FROM rust:1-trixie AS build
WORKDIR /source
COPY . .
RUN rustup target add "$(uname -m)-unknown-linux-musl"

FROM build AS build-server
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/source/target \
    cargo build --release --locked --package hangar-server && cp target/release/hangar-server /

FROM build AS build-bay
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/source/target \
    mkdir /hangar \
    && cargo build --release --locked --package hangar-host --package hangar-krun \
    && cargo build --release --locked --package hangar-agent --target "$(uname -m)-unknown-linux-musl" \
    && cp target/release/hangar-host target/release/hangar-krun /hangar/ \
    && cp "target/$(uname -m)-unknown-linux-musl/release/hangar-agent" "/hangar/hangar-agent-$(uname -m)" \
    && /hangar/hangar-host programs /hangar
COPY --from=kernel . /kernel
RUN cp "/kernel/$(uname -m)/kernel" "/hangar/hangar-kernel-$(uname -m)"

FROM debian:trixie-slim AS base
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*

FROM base AS bay
COPY --from=build-bay /hangar /opt/hangar
ENTRYPOINT ["/opt/hangar/hangar-host"]

FROM base AS server
COPY --from=build-server /hangar-server /usr/local/bin/
EXPOSE 7070
ENTRYPOINT ["hangar-server"]
