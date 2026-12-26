# Architecture

Hangar gives coding agents environments that keep out of each other's way, on the computer that it runs
on. It is a command-line tool, for people and for programs such as editors.

**Built**, **decided** and **proposed** mark where each part stands. So far there are bays of both types and
their environments. VM bays have been tried on a Mac and on arm64 Linux, but not yet on x86-64.

## In short

- A **bay** is a Linux system you set up as you like: a place in the hangar. It is a **VM**, or a lighter
  **container**.
- A bay holds many **environments**. Each has its own network, ports, Docker and processes. Files,
  tools and caches are shared.
- A bay starts as a copy of an OCI image, then lives on its own and updates with `apt` or `dnf`.
- The `hangar` command is the whole interface: no daemon, accounts or open ports. On another computer, it is
  run over SSH like any other.
- For companies, teams and home labs, there is [a server](server.md) with accounts, whose bays the same command uses.

## Why not v1's design

v1, a server with a web editor and a desktop app, gave each environment a VM on a read-only image, to be
thrown away after use. People kept them instead:

- **Updates hurt.** A newer image went underneath files the person had changed, which then hid it.
- **Files had to be shared back in**, with an NFS server, a kernel filesystem and conflict handling.
- **Space was wasted.** Each environment had its own Go, package and Docker caches.

What had to be separate was small: ports, containers and processes.

## Using it

Environments are what people use daily, so they get the short commands:

```sh
hangar create api --dir ~/src/api   # an environment; offers to make a bay if there is none
hangar shell api                    # a terminal in it, which outlives the connection
hangar run api -- npm test
hangar forward api 3000             # its port 3000, on this computer
hangar cp notes.txt api:            # a file into it; with -r also folders, and `api:PATH` first for out of it
hangar list
hangar limit api --memory 8G --cpus 4
hangar freeze api                   # also: thaw, stop, start, remove, terminals, close
hangar stats                        # what bays and environments use

hangar bay create work --type vm    # or container, which has to be said; --from ubuntu or rocky
hangar bay list                     # also: start, stop, resize, rebuild, copy, remove
hangar bay shell work               # a terminal in the bay itself; also: run, terminals, close
hangar snapshot create work         # a VM's files as they are now, to go back to; also: list, restore, remove
```

Someone with one bay never has to name it. A command that needs a bay or an environment starts it, and thaws
one that is frozen. **Built:** all of it.

## Bays

**Decided:** a bay is a VM-like Linux system holding many environments. The person chooses its type
when making it. There is no default, and Hangar never takes the other type by itself.

| | VM (libkrun 2) | Container |
|---|---|---|
| Pick it for | Everyday use, untrusted code | Hosts without `/dev/kvm`; a Linux host's folders at full speed |
| Protects the host | Yes | From accidents only: it is privileged |
| Needs on Linux | `/dev/kvm` | Docker access |
| Needs on a Mac | Apple silicon | OrbStack, Docker Desktop or similar |
| Needs on Windows | x86-64, Windows Hypervisor Platform | Docker Desktop or similar |

**Built:**

- The person's user in the bay has their name and user ID, and `sudo` without a password.
- A bay doesn't see the host's files, except folders shared with it.

### Shared folders

**Built.** Nothing is shared unless the person says so, for each bay: `hangar bay create --share ~/Projects`, or later
`hangar bay share work ~/Projects` and `unshare`, which count from the bay's next start on. With `--read-only` (or
`--share-read-only`), the bay can't change what is in the folder.

- **Place:** a folder in the person's home is at the same place in the bay's home, and any other at the same path. So
  `--dir ~/Projects/api` means the same with and without sharing. The home as a whole can't be shared, nor what a bay
  has of its own, such as `/etc`. Files that the bay already had there are covered until the folder is no longer shared.
- **How:** Docker mounts it for a container, and virtiofs, which is part of libkrun, for a VM. All environments of the bay
  have it.
- **Owners:** what is the person's on the computer is their user's in the bay, and what programs in the bay make there is
  the person's. In a VM, all files in the folder seem to be the user's. In a container on Linux, files of others keep their
  owners, and what `sudo` makes is `root`'s. For someone who uses Hangar as `root`, the two IDs are swapped in that folder,
  as their user in the bay is an ordinary one.
- **Changes** show on the other side at once: in a VM, after at most 20 ms. But programs in a VM that wait to be told of
  changes (inotify) aren't told of those that are made on the computer.
- **Size:** on Linux, a VM's process keeps each file open that the VM has looked at. With the usual limits, that is enough
  for about 500,000.
- **Speed:** a VM is slow with many small files there, so what is worked on much belongs in the bay. See
  [What has been tried](#what-has-been-tried).
- A folder that isn't there keeps the bay from starting, with a message that says so. Otherwise programs would write to
  an empty folder in the bay instead.

### Copying files

**Built.** `hangar cp` copies files into an environment, out of one, or from one to another, without a shared folder. It works the same
with a bay on a server, which can't share folders of the person's computer.

- **Paths:** `api:PATH` is in the environment `api`. As for `hangar run`, it starts in the environment's folder, or in the home with `~/`.
  `./a:b` is a file here with such a name.
- **As with `cp`,** a copy goes into a folder that is there and gets the given name otherwise, folders need `-r`, and copies are new files:
  they are the person's, and have the time of the copying. They can be run if they could be before. A link in a folder stays a link.
  In a folder that is there, a copy of `api:` or `api:~` is called `api`.
- **How:** the files go through the same connection as a program's input and output, as a tar archive. The agent reads or writes it as
  the person's user, so the bay needs no `tar`, and what the shell prints when it starts doesn't matter.
- **A file is replaced** once the whole new one has arrived. An interrupted copy leaves the files that were done, and no part of one.
- **What can't be read** is told and left out, and the command then fails at the end. Sockets and the like are left out too.
- **A bay isn't trusted** with where files go on the computer: it can't give a copy another name than the one that was asked for, nor have
  files written through a link that it sent before.

### Several people on one computer

**Built.** Each account has bays of its own, in a folder that only it can read, and names are its own too. In Docker,
which all share, a bay's container and volumes have an ID in their names besides.

What they still share:

- **Ports:** `hangar forward` listens on the computer's `localhost`, so a port is one person's at a time, and anyone on
  the computer can connect to it.
- **Memory, processors and disk:** a VM takes up to half of the memory unless `--memory` says otherwise, and as much disk as it wants
  unless `--disk` does. A container has no limit. Several busy bays can use up what there is.
- **Watching files:** Linux lets all container bays together have 128 watchers unless
  `fs.inotify.max_user_instances` is raised, which is enough for about 16. VMs have their own.
- **Docker:** whoever may use it is as good as `root`, and can get into everyone's container bays. People who are to be
  kept apart need VM bays, and no access to Docker.

People who sign in to the same account share its bays, and can stop and remove each other's.

### What is stored where

**Built.** A bay has three parts, so that each can be replaced without the others:

| Part | Holds | Replaced by |
|---|---|---|
| Hangar's | Kernel, agent | A new Hangar, at the bay's next start |
| System | The distribution, installed packages, `/etc` | `hangar bay rebuild`, for a new release or a broken system |
| Data | `/home`; in `/var/lib/hangar` environments, Docker's images and volumes, Docker itself | Never |

System and data are Docker volumes for a container and disks for a VM. The host keeps only a bay's
settings. Environments are recorded in the bay, so a bay is complete by itself.

`hangar bay rebuild` makes the new system beside the one that the bay has, while that goes on running. Then it stops the
bay, and starts it with the new one. If that can't be made or doesn't start, the bay keeps the one that it had. With
`--from`, it may be another distribution. The person's user gets the home that is there, and the files in it if its ID
is another than before.

Nothing a person installs may end up in Hangar's part. That was v1's mistake.

### Snapshots and copies

**Built,** for VMs. A snapshot is a copy of both disks at one moment, kept in the bay's folder:

```sh
hangar snapshot create work before-upgrade           # or without a name, for the next number
hangar snapshot restore work before-upgrade          # asks first, as what was changed since is lost
hangar snapshot restore work before-upgrade --as old # another bay instead, beside the first
hangar bay copy work work2                           # another bay like this one now
```

- **It takes no time, and the bay goes on running,** where the file system can copy files at once: APFS, Btrfs and XFS. The copies share
  what the bay doesn't change, and `hangar snapshot list` says how much deleting each would free.
- **On others, such as ext4,** the bay has to be stopped, and each snapshot takes as much space as the bay.
- **Of a bay that runs,** a snapshot has the files as if the power had failed just then, after all that programs wrote was put on the disks.
  Programs that were running aren't in it.
- **Restoring** brings back the system too, so it undoes `hangar bay rebuild` and `apt upgrade`. The bay keeps its size and shared folders
  as they are now, and starts again if it ran.
- **Snapshots are deleted with the bay.** They are on the same disk, so they are no backup. A bay on a server has [backups](server.md#backups).
- **A copy** has the environments with their Dockers, and shares the same folders. It starts when it is first used.

A container's files are in Docker's volumes, which can only be copied file by file, so containers have neither.

### Suspending

**Built,** for VMs. `hangar bay suspend work` writes the bay's memory to the disk and ends its process. Whatever uses the bay next has it go
on where it was: programs, terminals and containers, with files that they have open, also in shared folders.

- **It frees the bay's memory, and outlasts a restart of the computer.** `hangar bay suspend --all` is for just before one. Without it, a
  restart ends the bays as if their power had failed.
- **Time and space:** a bay with 700 MB in use took 3 to 4 s to suspend and 0.4 s to go on, on a Mac, and 1.2 GB of the disk meanwhile. What
  the bay only keeps of files is dropped first.
- **Connections to elsewhere are lost,** as after a computer's sleep: programs have to connect again. So is a file in a shared folder that was
  deleted while a program had it open.
- **It goes on as it was,** with the size, the shared folders and the kernel that it had, and with a copy of the program that ran it, so a
  new version of Hangar can come in between. On another processor it may not go on. The command then says so, and `hangar bay stop` gives up
  what ran in it and keeps the files.
- **`hangar bay stop`** has a suspended bay go on for a moment, so that its programs can end by themselves.
- **A snapshot or a copy** of a suspended bay has its files only. Restoring an earlier snapshot gives up its memory, which knows other files.
- **Its memory is in the bay's folder** as it was, with all secrets that programs had in it. Only the person can read it there.

If the power fails while a bay is being suspended or goes on, it is one that was running, never one with an old memory for newer disks.

### Templates

**Built:**

- A bay starts from an OCI image, which is copied and then has no part in it. A newer one affects only
  bays made later.
- Hangar's own, `ubuntu` and `rocky`, are a `Dockerfile` each (`templates/`): the distribution's image plus
  systemd and common tools. They are built where they are used: by Docker for containers, and by a VM of
  Hangar's for VMs. Any other image with systemd works too.
- `ENTRYPOINT` and `CMD` are ignored, as systemd starts the bay. `ENV` is kept, in
  `/etc/environment`.

### VM bays

**Built.** Each VM is a process of its own, `hangar-krun`, which outlives the command that starts it. There is
no daemon. Its files are in a folder, and whether it runs is told by a lock that it holds there.

- **Start:** the kernel starts the agent, which is all that its first file system holds. The agent mounts the disks
  and becomes the distribution's own `systemd`. So a system needs nothing of Hangar's installed.
- **Kernel:** Hangar's own (`kernel/`), without modules, so whatever Docker and common tools need is built in.
- **Disks:** files that seem to be 1 TB and take only the space that is used. What is deleted in the bay is given
  back. They hold ext4.
- **Templates:** Hangar downloads the image from its registry, without Docker. A VM unpacks it and installs the
  packages, as macOS can't write ext4. Bays are copies of the result, which share its space where the file system can
  do that (APFS, Btrfs, XFS).
- **Memory:** at most half of the computer's, or `--memory`. `hangar bay resize` changes it and the number of processors
  from the VM's next start on, so that nothing that runs is ended for it. What the bay frees goes back to the computer. So does, over some
  minutes, what it keeps of files that it no longer reads.
- **Network:** `gvproxy`, a separate program, makes the bay's connections with the computer's own. A bay can't reach
  services that listen only on the computer's `localhost`, nor have ports opened there. Hangar downloads it at the first use, pinned by
  hash.
- **Way in:** a socket on the computer that leads to one in the bay (vsock), where systemd starts an agent for each
  connection.
- **Clock:** the bay's stands still while the computer sleeps, so a small service follows the computer's.
- **Reboot:** a bay that is rebooted from inside stops, and starts at its next use. Programs get 5 s to end.

macOS lets only signed programs use its hypervisor. Hangar signs its copy of `hangar-krun` itself, for this
computer only, which needs no account with Apple.

## Environments

**Decided:** they prevent accidents and are not a security boundary. Caches are kept once.

| Each environment's own | Shared by the bay |
|---|---|
| Network: ports, `localhost`, firewall | Home, projects, tools, sign-ins |
| Containers, volumes, list of images | Docker's image layers |
| Process IDs, `/tmp` | Go, npm, Cargo and other caches |
| Limits on memory and processors | Services started by `systemctl` |

**Built:**

- **An environment is a systemd slice** (`hangar-env-NAME.slice`) with its programs, terminals and Docker
  inside, so freezing, stopping and limiting take in all of them. A service in it holds the namespaces:
  network, mounts, process IDs, host name.
- **It doesn't own files.** It has a folder to start in. Two agents on one repository use two git
  worktrees, which Hangar doesn't manage.
- **Its network** is a pair of addresses from `10.213.0.0/16`, joined to the bay's by NAT. It reaches
  the internet and the bay, and is reached by `hangar forward`.
- **Freezing** pauses programs where they are. Whatever uses the environment next thaws it.
- **When memory runs out**, in an environment with a limit or in the whole bay, the kernel ends the program that takes
  the most. Hangar's own processes are the last to go, so the environment and its terminals stay.

A tool that finds another environment's lock file may think it stale, as the process it names isn't
visible. That is the price of `pkill node` staying inside.

### Docker

**Built.** Each environment has a whole Docker of its own: `dockerd` and `containerd`, in its namespaces and
its slice. So one can't list, stop or break another's containers, and `docker run -v /tmp/x:/x` means the
environment's own `/tmp`. systemd starts it at the first use of its socket, or with the environment if that
has containers, as some may be set to always run.

What would cost space is kept once, below all of them:

```text
environment api    dockerd ── containerd ──┐
environment web    dockerd ── containerd ──┤
                                           └── hangar-agent images    layers and downloads, each once
```

- `hangar-images.service` is a storage plugin for containerd, of the two kinds it knows: for unpacked layers
  and for downloads. It has a socket for each environment, at which that sees only its own images.
- A layer is known by its content and that of the layers below it, a download by its hash. An environment
  that wants what another has gets it without a download. What the last one removes is deleted.
- A build cache belongs to one environment. Built images share the layers that they start from, and also those that the build cache has:
  Docker unpacks each image that it has built, and the store compares the files with those that the build left. So a build is on the disk
  once, not twice: an image with a Next.js project and its tools took 1 GB rather than 2.

Docker, buildx and compose are the official builds, of versions that Hangar pins by hash. A bay downloads
them when its first environment is made (about 170 MB), and deletes a version once no environment runs with it.

**Disk space** is what the first version of Hangar wasted most, so:

- **The build cache of an environment has a limit of 20 GB.** Docker's own is three quarters of the disk, and a VM's looks as if it had 1 TB.
  Who sets `builder.gc` in the bay's `/etc/docker/daemon.json` has that instead. The file is for all environments, from their next start on.
- **`hangar bay clean`** deletes the build caches of all environments, and images without a name that no container uses. With `--images`, those
  with a name go too. Containers and volumes stay. It starts environments that are stopped and stops them again, but leaves out those that are
  frozen or have containers that would start with them.
- **What a VM deletes is free on the computer** at once, unless a snapshot has it too.
- **On the computer,** templates and programs for VMs that nobody used for 30 days are deleted.

## The agent

**Built.** `hangar-agent` is Hangar's part in the bay. Nothing of it keeps running to serve connections:
each connection starts its own (by `docker exec` in a container, by systemd in a VM), serves one request
and ends.

- **The command brings its own agent.** It asks for the agent it was built with, by a hash of the file, and
  puts it into the bay if it isn't there. So an update needs no restart, two versions of Hangar can use one
  bay, and the protocol needs no versions.
- **A program ends with its connection.** Each runs in a systemd scope, so all that it started can be ended
  with it.
- **A terminal outlives connections.** Each is held by a process of its own, a systemd service, which keeps
  the agent it was started with. So what is said to one may only gain optional fields. It follows what is on
  the screen and draws it for a client that attaches. Sending old output again would not do: a terminal would
  answer the questions in it, into the shell.
- **Environments outlive an update too**, with the agent that they were started with. So the commands to the
  image store, and what is in `/run/hangar/environments`, may only gain optional parts.
- **Programs start through a login shell**, as many tools add themselves to the `PATH` in its startup files.
  What those print is kept out of the program's output.

**Proposed, for later:** `hangar run -A` and `hangar shell -A` let programs use the SSH agent that `SSH_AUTH_SOCK` of the command
leads to, while it is connected. That may be the computer's own, or one that `ssh -A` brought there: which one, and
whether, is for the person or the editor to say. Hangar keeps no keys, and copies none into the bay. It is off unless
asked for, as in `ssh`, since all that runs in the environment could use the keys.

## Reaching it

**Built.** A connection carries one request, and messages both ways: input, output, window
sizes, signals and the exit code. The command may send only so much input that the program hasn't taken,
so a program that doesn't read never holds up an interrupt.

**Decided:** Hangar knows the bays of the computer that it runs on, and those of [servers](server.md) that the person
signed in to. Those of any other computer are used by running it there, so connecting, signing in and installing it
there are left to `ssh` and to editors, which need them for more than bays:

```sh
ssh devbox hangar list --json
ssh -t devbox hangar shell api
ssh -L 3000:localhost:3000 devbox hangar forward api 3000
```

**Built:** `hangar forward` carries all its connections over one, as starting an agent for each would be slow.
Each has a limit on what may be on its way, so one that isn't read doesn't hold up the others.

### Editors and other programs

**Decided:** Hangar has no editor and no UI, and its plan doesn't depend on any editor. In Jolt, a plugin
is to offer environments as places to work in. That is Jolt's work.

**Decided:** Hangar provides the place, its terminals and a way to run programs, and doesn't know what they are for.
Whether a coding agent works or waits for an answer, cloning repositories, and showing a desktop are for the
editor, which can run a helper of its own in the environment.

**Built.** Such a program runs the `hangar` command, and needs these things of it:

- `hangar list --json`, and `--json` on every command that reports something. Its format is stable.
- `hangar list --json --watch`, which keeps running and writes the whole list again, on a line of its own, after
  each change, so that nobody has to ask again and again. `hangar bay list` can do so too. Neither starts a bay, and
  both end once nobody reads them.
- `hangar stats --json`, with `--watch` too, for what bays and environments use. It is a command of its own as that
  changes all the time, and `list` tells only of what someone did.
- `hangar run ENV -- PROGRAM`, which passes standard input, output and the exit code through untouched
  and adds nothing of its own. An editor can start its own remote helper this way, and do files, git and
  language servers through it.

The protocol between the command and the agent stays internal, so it can change freely.

**Built:** `hangar-types`, a small crate for such programs that are in Rust. It has the types of what `--json` writes, which the
command itself uses too. It runs nothing and opens nothing, so it also works in a plugin that is WebAssembly, as Jolt's are and will
stay: the plugin says what to run, and the editor runs it. **Proposed:** it also makes the arguments of commands, which is to be written
along with the first such plugin.

A crate that does the work itself would not do. WebAssembly can't run a VM, over `ssh` the command is needed anyway, and a program with
a Hangar of its own inside could be of another version than the one that has the bays. If starting a command each time is ever too slow
(it takes 4 ms), one that stays and answers many requests is the next thing to try.

## A shared server

A server that people sign in to, for companies, teams and home labs. It gives them bays on its machines, or in
Kubernetes, where each bay is a pod. Both are **built**. The bay, the agent and the protocol are the same; the server is another way to reach
them. [`server.md`](server.md) has the design.

## Crates

| Crate | Purpose |
|---|---|
| `hangar-types` | What other programs read: `--json`, and the server's API. Only types |
| `hangar-proto` | The protocol, and carrying many connections over one |
| `hangar-bay` | Bays on this host: settings, storage, templates, and the two kinds |
| `hangar-agent` | Runs in a bay and holds its environments. Linux only |
| `hangar-krun` | The process that runs a VM bay, with libkrun |
| `hangar-files` | Copying files, on either side |
| `hangar-link` | How the command and hosts reach a server |
| `hangar-server` | The server: accounts, whose bay is where, and passing on connections |
| `hangar-host` | Runs a server's bays on a machine, each confined, and the one bay of a pod |
| `hangar` | The command |

[`web`](../web) has the pages of the server's web interface, which the server has in it once they are built.

## libkrun

**Built:** VM bays use [our fork of libkrun](https://github.com/csnewman/libkrun), its branch `hangar`: upstream's 2.0 with changes that
wait to be merged there. `Cargo.toml` has the commit. Once a release of upstream has what a bay needs, that can take its place.

A disk has a queue for each processor of the VM, up to four. Measured on 2026-12-25 against libkrun 2.0.0, on a Mac and on arm64 Linux:

- With 4 KiB requests from 8 threads, 16 at once from each, reads are 3.8 times as fast on the Mac and 7 times on Linux, and writes
  2.3 and 2.1 times. Eight queues are slower than four.
- With 32 at once from one thread, reads are a third slower on Linux, as a queue works on one at a time.
- Everyday work is as fast as before: loading a Docker image, a build of Go's standard library, Postgres. Reading many files takes
  about a sixth less time.
- io_uring stays off. It's for disks that aren't in the computer's cache, and has Postgres be about 6% slower with those that are.

| Also in the fork | For Hangar |
|---|---|
| Suspending to disk | [Used](#suspending) |
| Growing a VM's memory (virtio-mem) | Not needed: free memory goes back to the host |
| PCI on arm64 Linux, more for the GPU | Not needed |
| A longer queue for new connections | The command tries again. 150 at once all got through with 5 |

## Order of work

Each step ends with something usable:

1. **A bay and a shell.** Built.
2. **Environments.** Built.
3. **VM bays.** Built. Still to be tried on x86-64.
4. **Following changes.** Built. `hangar list --watch`.
5. **Changing a VM's size.** Built. `hangar bay resize`.
6. **Rebuilding a bay.** Built. `hangar bay rebuild`: a new system with the same data.
7. **Resource use.** Built. `hangar stats`: what each bay and environment takes of processors, memory and disk.
8. **Shared folders.** Built. `hangar bay share`: some of the computer's folders in a bay.
9. **A shared server.** See [`server.md`](server.md), which has steps of its own. The first five are built.
10. **Windows.**

Left out for now: builds to install, passing on the SSH agent, the GPU, a Linux desktop, saving a bay as a template, keeping unused
image layers for a while, one build cache for all environments.

## To try early

- **libkrun on Windows**, new in 2.0 and still called "in development".

## What has been tried

In December 2026, by hand, on a Mac (M3 Pro), with containers under OrbStack:

- **Bays:** Ubuntu 26.04 and Rocky 10, side by side, each with systemd and two environments. Both
  environments ran a container named `web` on port 3000. Freezing or stopping one took its containers
  with it and left the other's running. Replacing the outer container kept files, images and
  containers.
- **Environments, as built:** making one took 0.15 s, freezing 0.17 s, and the first use of its Docker 0.6 s.
- **Docker's storage**, with `postgres:17` in two environments:

  | | Download | Unpacked | Interference |
  |---|---|---|---|
  | One containerd, a list of images each | Once, 165 MB | Twice, 995 MB | None |
  | One containerd, one list | Once | Once | One ran the other's build, and its prune removed the other's images |
  | **As built:** a containerd each, on a shared store | Once | Once, 498 MB | None |

  The second environment had the image after 1.1 s. When both pulled at once, both downloaded it, and one copy
  was kept.
- **`hangar forward`** carried 285 MB/s each way over 20 connections, and opened 300 in 0.06 s.
- **`hangar cp`** with a VM took 1.8 s for 1 GB either way, and for 20,000 small files 1.7 s in and 2.6 s out.
- **VM bays**, on a Mac: the first took 12 s to make, its template included. Later ones start in 0.5 s and stop in 0.6 s, and a
  command takes 0.03 s. A bay that does nothing took 0.5% of one processor and 100 to 200 MB of memory. After
  work on 170,000 files, 1.7 GB were back to about 0.5 GB within 10 s. Of 1.7 GB of files that were read once, nearly half
  had been given back after seven minutes.
- **VM and container** were about as fast:

  | | VM | Container |
  |---|---|---|
  | Unpacking Linux's source, 87,000 files | 2.8 s | 3.8 s |
  | Copying it | 2.2 s | 1.3 s |
  | Reading all of it | 0.9 s | 0.8 s |
  | Writing 2 GB | 2.1 s | 2.2 s |
  | 500 small writes, each waited for | 1.4 s | 0.8 s |
  | Output of `hangar bay run` | 950 MB/s | 890 MB/s |
- **Cost:** an environment used 0.5 MB of memory, and its Docker about 60 MB once started.

- **Shared folders** on a Mac, with a git repository of 2000 small files:

  | | VM, its own disk | VM, shared | Container, its own | Container, shared |
  |---|---|---|---|---|
  | Making the files | 75 ms | 590 ms | 99 ms | 208 ms |
  | `git add` | 25 ms | 720 ms | 10 ms | 136 ms |
  | `git status` | 6 ms | 55 ms | 6 ms | 10 ms |
  | Deleting all | 14 ms | 320 ms | 18 ms | 136 ms |
  | Writing 500 MB | 0.4 s | 0.5 s | 0.5 s | 0.3 s |

  So projects belong in the bay. v1 had a home over NFS, which was 4-25 times slower than a disk.
