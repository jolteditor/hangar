# Architecture

Hangar gives coding agents environments that keep out of each other's way, on this computer or one
reached over SSH. It is a command-line tool, for people and for programs such as editors.

**Built**, **decided** and **proposed** mark where each part stands. So far there are container boxes,
with programs and terminals in them, on this computer.

## In short

- A **box** is a Linux system you set up as you like. It is a **VM**, or a lighter **container**.
- A box holds many **environments**. Each has its own network, ports, Docker and processes. Files,
  tools and caches are shared.
- A box starts as a copy of an OCI image, then lives on its own and updates with `apt` or `dnf`.
- The `hangar` command is the whole interface. Over SSH it runs itself on the other computer: no daemon,
  accounts or open ports.

## Why not v1's design

v1, a server with a web editor and a desktop app, gave each environment a VM on a read-only image, to be
thrown away after use. People kept them instead:

- **Updates hurt.** A newer image went underneath files the person had changed, which then hid it.
- **Files had to be shared back in**, with an NFS server, a kernel filesystem and conflict handling.
- **Space was wasted.** Each environment had its own Go, package and Docker caches.

What had to be separate was small: ports, containers and processes.

## Using it

**Proposed.** Environments are what people use daily, so they get the short commands:

```sh
hangar create api --dir ~/src/api   # an environment; offers to make a box if there is none
hangar shell api                    # a terminal in it, which outlives the connection
hangar run api -- npm test
hangar forward api 3000             # its port 3000, on this computer
hangar list
hangar freeze api                   # also: thaw, stop, start, remove

hangar box create work --from ubuntu --type vm
hangar box list                     # also: start, stop, rebuild, remove
hangar box shell work               # a terminal in the box itself; also: run, terminals, close

hangar --host devbox list           # any command, on another computer
```

Someone with one box never has to name it. **Built:** `hangar box`, without `rebuild` and VMs. Any command
that needs a box starts it.

## Boxes

**Decided:** a box is a VM-like Linux system holding many environments. The person chooses its type.

| | VM (libkrun 2) | Container |
|---|---|---|
| Pick it for | Everyday use, untrusted code | Hosts without `/dev/kvm`; a Linux host's folders at full speed |
| Protects the host | Yes | From accidents only: it is privileged |
| Needs on Linux | `/dev/kvm` | Docker access |
| Needs on a Mac | Apple silicon | OrbStack, Docker Desktop or similar |
| Needs on Windows | x86-64, Windows Hypervisor Platform | Docker Desktop or similar |

**Proposed:**

- The VM is the default. Hangar never falls back to a container by itself: it says why and asks.
- The type is set when the box is made.
- A box doesn't see the host's files, except folders shared with it.

**Built:** the person's user in the box has their name and user ID, and `sudo` without a password.

### What is stored where

**Built** for containers. A box has three parts, so that each can be replaced without the others:

| Part | Holds | Replaced by |
|---|---|---|
| Hangar's, read-only | Kernel, agent, containerd, Docker | A new Hangar, at the box's next start |
| System | The distribution, installed packages, `/etc` | `hangar box rebuild`, for a new release or a broken system |
| Data | `/home`, environments, Docker's images and volumes | Never |

System and data are Docker volumes for a container and disks for a VM. The host keeps only a box's
settings. Environments are recorded in the box, so a box is complete by itself.

Nothing a person installs may end up in Hangar's part. That was v1's mistake.

### Templates

**Built:**

- A box starts from an OCI image, which is copied and then has no part in it. A newer one affects only
  boxes made later.
- Hangar's own, `ubuntu` and `rocky`, are a `Dockerfile` each (`templates/`): the distribution's image plus
  systemd and common tools. Docker builds them where they are used. VM boxes will need them published, as
  they can't rely on Docker. Any other image with systemd works too.
- `ENTRYPOINT` and `CMD` are ignored, as systemd starts the box. `ENV` is kept, in
  `/etc/environment`.

## Environments

**Decided:** they prevent accidents and are not a security boundary. Caches are kept once.

| Each environment's own | Shared by the box |
|---|---|
| Network: ports, `localhost`, firewall | Home, projects, tools, sign-ins |
| Containers, volumes, list of images | Docker's image layers |
| Process IDs, `/tmp` | Go, npm, Cargo and other caches |
| Limits on memory and processors | Services started by `systemctl` |

**Proposed:**

- **An environment is a systemd slice** with its Docker and its terminals inside, so freezing, stopping
  and limiting are systemd's work.
- **Its Docker starts at first use.** One nobody uses costs nothing.
- **It doesn't own files.** It has a folder to start in. Two agents on one repository use two git
  worktrees, which Hangar doesn't manage.
- **Docker's layers are kept once** by one containerd for the box. Each environment keeps its own list
  of images, so a build or a prune in one doesn't affect another.

A tool that finds another environment's lock file may think it stale, as the process it names isn't
visible. That is the price of `pkill node` staying inside.

## The agent

**Built.** `hangar-agent` is Hangar's part in the box. Nothing of it keeps running to serve connections:
each connection starts its own (`docker exec` for a container; systemd will for a VM), serves one request
and ends.

- **The command brings its own agent.** It asks for the agent it was built with, by a hash of the file, and
  puts it into the box if it isn't there. So an update needs no restart, two versions of Hangar can use one
  box, and the protocol needs no versions.
- **A program ends with its connection.** Each runs in a systemd scope, so all that it started can be ended
  with it.
- **A terminal outlives connections.** Each is held by a process of its own, a systemd service, which keeps
  the agent it was started with. So what is said to one may only gain optional fields. It follows what is on
  the screen and draws it for a client that attaches. Sending old output again would not do: a terminal would
  answer the questions in it, into the shell.
- **Programs start through a login shell**, as many tools add themselves to the `PATH` in its startup files.
  What those print is kept out of the program's output.

**Proposed:** the box uses the client's SSH keys while a client is connected, through SSH agent forwarding.
Keys aren't copied into the box.

## Reaching it

**Built** on this computer. A connection carries one request, and messages both ways: input, output, window
sizes, signals and the exit code. The command may send only so much input that the program hasn't taken,
so a program that doesn't read never holds up an interrupt.

**Proposed:** on another computer, the command runs itself:

```text
hangar ── the box's agent                     this computer
hangar ── ssh HOST hangar ── the box's agent  another one
```

- The user's own `ssh` brings its configuration, keys and jump hosts. If the other computer has no
  matching Hangar, the command offers to install it.
- `hangar forward` needs many connections at once, for which starting an agent each is slow. It is to
  carry them all over one.

### Editors and other programs

**Decided:** Hangar has no editor and no UI, and its plan doesn't depend on any editor. In Jolt, a plugin
is to offer environments as places to work in. That is Jolt's work.

**Proposed.** Such a program runs the `hangar` command, and needs three things of it. For boxes, the first
and last are built.

- `hangar list --json`, and `--json` on every command that reports something. Its format is stable.
- `hangar list --json --watch`, which keeps running and writes a line for each change, so that nobody has
  to ask again and again. Slow commands report their progress the same way.
- `hangar run ENV -- PROGRAM`, which passes standard input, output and the exit code through untouched
  and adds nothing of its own. An editor can start its own remote helper this way, and do files, git and
  language servers through it.

The protocol between the command and the agent stays internal, so it can change freely.

## For companies

Later: a server that gives people VM boxes on shared hosts, with sign-in, quotas and an audit log. The
box, the agent and the protocol stay the same; the server is another way to reach them.

## Crates

| Crate | Purpose |
|---|---|
| `hangar-proto` | The protocol's types and encoding. No I/O |
| `hangar-box` | Boxes on this host: settings, storage, templates, and the two kinds |
| `hangar-agent` | Runs in a box and holds its environments. Linux only |
| `hangar` | The command, and reaching other computers over SSH |

Later: `hangar-krun`, the process that runs a VM box (macOS requires such a program to be signed for it),
and `hangar-server`.

## libkrun

**Decided:** VM boxes use upstream's libkrun, 2.0 or newer, not a fork. v1 had a fork with 49 changes. Those
that a box needs are in 2.0.0: huge pages, pausing, faster device notifications, and fixes for a network that
died under fast downloads and for one slow reader that held up all connections. The rest:

| Not in 2.0.0 | For Hangar |
|---|---|
| Suspending to disk | Left out |
| Growing a VM's memory (virtio-mem) | Not needed: free memory goes back to the host |
| Parallel disk writes, more queues, io_uring | To be measured. If it matters, upstream first |
| PCI on arm64 Linux, more for the GPU | Not needed |
| A longer queue for new connections, 5 now | Keep to few connections at once |

## Order of work

Each step ends with something usable:

1. **A box and a shell.** Built.
2. **Environments.** Network, processes, Docker with shared layers, `forward`, freezing, limits.
3. **VM boxes.** libkrun on a Mac, then Linux. They become the default.
4. **Other computers.** `--host`, and installing Hangar there.
5. **Windows.**

Left out for now: the GPU, a Linux desktop, suspending to disk, saving a box as a template.

## To try early

- **Sharing Docker's layers** needs a storage plugin for containerd, which skips unpacking a layer the
  plugin says it has. If it doesn't work out, layers are stored once per environment.
- **A box under libkrun**, as upstream has it.
- **An environment as a slice** with its own process IDs, and Docker started at first use.
- **libkrun on Windows**, new in 2.0 and still called "in development".

## What has been tried

In December 2026, by hand, in containers under OrbStack:

- **Boxes:** Ubuntu 26.04 and Rocky 10, side by side, each with systemd and two environments. Both
  environments ran a container named `web` on port 3000. Freezing or stopping one took its containers
  with it and left the other's running. Replacing the outer container kept files, images and
  containers.
- **Docker's storage**, with `postgres:17` in two environments:

  | | Download | Unpacked | Interference |
  |---|---|---|---|
  | One containerd, a list of images each | Once, 165 MB | Twice, 995 MB | None |
  | One containerd, one list | Once | Once | One ran the other's build, and its prune removed the other's images |

- **Cost:** an environment's Docker answered in about 0.2 s and used about 60 MB.

v1 measured shared folders over virtiofs at 2-7 times slower than a disk for creating and deleting many
files, and a home over NFS at 4-25 times slower. So projects belong in the box.
