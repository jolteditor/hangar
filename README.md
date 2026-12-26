# Hangar

Hangar gives each coding agent its own environment, on your machine or a remote one.

> **Status:** early and under active development. Expect missing features and breaking changes. Tested
> on Apple silicon and arm64 Linux, not yet on x86-64.

## Features

- **Isolated environments:** each has its own ports, processes and Docker.
- **Shared files:** code, tools, sign-ins and caches are stored once, for all environments.
- **VMs or containers:** a lightweight VM through [libkrun](https://github.com/containers/libkrun),
  or a Docker container.
- **Persistent terminals:** close the window and come back later.
- **Snapshots:** restore, copy or suspend a VM.
- **Servers:** shared machines or Kubernetes for a team, with accounts and a web interface. See
  [`docs/server.md`](docs/server.md).

Hangar is a command-line tool. [Jolt](https://github.com/jolteditor/jolt) will use it from the editor.

## Bays and environments

A **bay** is a Linux system. An **environment** is a workspace inside it. Use one bay, with an
environment for each task.

| Change | Applies to |
|---|---|
| Files, `apt install`, `systemctl` services | The whole bay |
| Ports, processes, Docker, `/tmp` | One environment |

You have `sudo` in both. Environments prevent accidents and aren't a security boundary. For that, use
separate VM bays.

## Usage

```sh
hangar bay create work --type vm      # or --type container; --share ~/src for a folder of yours
hangar create api --dir ~/src/api     # an environment that starts in this folder of the bay
hangar shell api                      # open a terminal
hangar run api -- docker run -d -p 3000:80 nginx
hangar forward api 3000               # its port 3000, on localhost
hangar cp notes.txt api:              # copy a file in
hangar bay shell work                 # a terminal in the bay, outside any environment
```

`hangar --help` lists all commands.

## Installation

TODO

## Building and running

Hangar needs a recent stable Rust toolchain and Docker. On Intel and AMD, replace `aarch64` with
`x86_64`.

```sh
rustup target add aarch64-unknown-linux-musl                     # once
cargo build -p hangar-agent --target aarch64-unknown-linux-musl  # the part that runs in a bay
kernel/build.sh                                                  # once, for VMs: takes some minutes
cargo build
target/debug/hangar --help
```

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for the tests and the web interface, and
[`docs/architecture.md`](docs/architecture.md) for the design.

## License

Hangar is licensed under the [Apache License 2.0](LICENSE).
