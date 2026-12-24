# Hangar

A hangar for your coding agents: isolated environments on your own machine, or on one you reach over
SSH.

> **Status:** being designed. Nothing works yet.

Several agents working at once get in each other's way: they fight over ports, containers and
databases. Hangar gives each piece of work an environment with its own network and its own Docker,
while your files, tools and caches stay shared.

Hangar is a command-line tool without an editor or a UI of its own. Editors can use its environments as
places to work in, as [Jolt](https://github.com/jolteditor/jolt) is meant to.

See [`docs/architecture.md`](docs/architecture.md) for the design and what is still open.

## Building

Hangar needs a recent stable Rust toolchain (edition 2024).

```sh
cargo run -p hangar  # runs the command
cargo test           # runs the tests
cargo fmt            # formats the code; run before every commit
```

## License

Hangar is licensed under the [Apache License 2.0](LICENSE).
