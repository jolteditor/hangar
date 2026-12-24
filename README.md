# Hangar

A hangar for your coding agents: isolated environments on your own machine, or on one you reach over
SSH.

> **Status:** early. Environments work, in boxes that are containers on this computer. VMs and other computers
> are to come.

Several agents working at once get in each other's way: they fight over ports, containers and
databases. Hangar gives each piece of work an environment with its own network and its own Docker,
while your files, tools and caches stay shared.

Hangar is a command-line tool without an editor or a UI of its own. Editors can use its environments as
places to work in, as [Jolt](https://github.com/jolteditor/jolt) is meant to.

See [`docs/architecture.md`](docs/architecture.md) for the design and what is still open.

## Trying it

It needs Docker, such as OrbStack or Docker Desktop on a Mac, and a recent stable Rust toolchain. On a
computer with an Intel or AMD processor, replace `aarch64` with `x86_64`.

```sh
rustup target add aarch64-unknown-linux-musl
cargo build -p hangar-agent --target aarch64-unknown-linux-musl  # Hangar's part inside a box
cargo build
alias hangar="$PWD/target/debug/hangar"

hangar box create work --type container   # a Linux system for environments: Ubuntu, or --from rocky
hangar create api --dir src/api           # an environment in it, for this folder in the box
hangar shell api                          # a terminal, which outlives its window
hangar run api -- docker run -d -p 3000:80 nginx
hangar forward api 3000                   # http://localhost:3000, until interrupted
hangar list
hangar remove api                         # with its containers; the box's files stay
hangar box remove work                    # with all files in it
```

## Building

```sh
cargo test                           # runs the tests that need nothing else
cargo test -p hangar -- --ignored    # runs those with real boxes, in Docker
cargo fmt                            # formats the code; run before every commit
```

## License

Hangar is licensed under the [Apache License 2.0](LICENSE).
