# The server, without what machines with bays need. Built from the repository's root: docker build -f deploy/Dockerfile .

FROM rust:1-trixie AS build
WORKDIR /source
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/source/target \
    cargo build --release --locked --package hangar-server && cp target/release/hangar-server /

FROM debian:trixie-slim
COPY --from=build /hangar-server /usr/local/bin/
EXPOSE 7070
ENTRYPOINT ["hangar-server"]
