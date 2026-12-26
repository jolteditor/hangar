# Contributing

Build Hangar first, as the [README](README.md#building-and-running) describes.

## Tests

```sh
cargo test                                # needs nothing else
cargo test -p hangar -- --ignored         # real bays; or only container:: or vm::
cargo test -p hangar-server -- --ignored  # the server, with a Postgres in Docker
```

Before each commit, run `cargo test`, `cargo clippy --workspace --all-targets` and `cargo fmt`.

## Web interface

The server's web interface is in `web` and needs Node.js 22 or later. The server includes the pages
that were there when it was built, so run `cargo build` after `npm run build`.

```sh
cd web
npm ci
npm run build
npm run check                             # types and unit tests
npm test                                  # the pages in Google Chrome; needs Docker
```
