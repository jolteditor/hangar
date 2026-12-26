# Hangar

A hangar for your coding agents: isolated environments on your own machine, or on one you use over
SSH.

> **Status:** early. Environments work on this computer, in bays that are VMs or containers. VMs have been tried
> on a Mac with Apple silicon and on arm64 Linux, but not yet on x86-64. There are no builds to install yet.

Several agents working at once get in each other's way: they fight over ports, containers and
databases. Hangar gives each piece of work an environment with its own network and its own Docker,
while your files, tools and caches stay shared.

Hangar is a command-line tool without an editor or a terminal of its own. Editors can use its environments as
places to work in, as [Jolt](https://github.com/jolteditor/jolt) is meant to.

For a team or a home lab, there is also a server that people sign in to, with bays on its machines or in a Kubernetes
cluster, and a web interface to manage them. See [`docs/server.md`](docs/server.md) for how to set it up, and what is still missing.

See [`docs/architecture.md`](docs/architecture.md) for the design and what is still open.

## Trying it

It needs a recent stable Rust toolchain, and Docker, such as OrbStack or Docker Desktop on a Mac. VMs use Docker only
to build their kernel, which takes some minutes once. On a computer with an Intel or AMD processor, replace `aarch64`
with `x86_64`.

```sh
rustup target add aarch64-unknown-linux-musl
cargo build -p hangar-agent --target aarch64-unknown-linux-musl  # Hangar's part inside a bay
cargo build
kernel/build.sh                                                  # the kernel of VMs
alias hangar="$PWD/target/debug/hangar"

hangar bay create work --type vm          # a Linux system for environments, or --type container
hangar create api --dir src/api           # an environment in it, for this folder in the bay
hangar shell api                          # a terminal, which outlives its window
hangar run api -- docker run -d -p 3000:80 nginx
hangar forward api 3000                   # http://localhost:3000, until interrupted
hangar cp notes.txt api:                  # a file of this computer into that folder; `hangar cp api:notes.txt .` for back
hangar list
hangar remove api                         # with its containers; the bay's files stay
hangar bay share work ~/Downloads         # a folder of this computer in the bay too, from its next start on
hangar snapshot create work               # a VM's files as they are now, for `hangar snapshot restore`
hangar bay suspend work                   # puts a VM aside with all that runs in it, until it is used again
hangar bay clean work                     # deletes Docker's build caches, to free disk space
hangar bay remove work                    # with all files in it
```

## Building

```sh
cargo test                           # runs the tests that need nothing else
cargo test -p hangar -- --ignored    # runs those with real bays; or only container:: or vm::
cargo test -p hangar-server -- --ignored    # runs those of the server, which start a Postgres in Docker
cargo fmt                            # formats the code; run before every commit
```

The server's web interface is in `web`, and needs Node.js 22 or later. A server that is built after it has it:

```sh
cd web
npm ci
npm run build                        # and then `cargo build` for a server with these pages
npm run check                        # checks the types, and runs the tests that need nothing else
npm test                             # runs those with Google Chrome and a sample server, which needs Docker
```

## License

Hangar is licensed under the [Apache License 2.0](LICENSE).
