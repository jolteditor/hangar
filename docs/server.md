# A shared server

The first five of its [steps](#order-of-work) are **built**. Everything that isn't marked as **built** or **decided** is **proposed**. This adds to [the architecture](architecture.md), whose words it uses.

People sign in to a server, and get bays on its machines or in a Kubernetes cluster. They use them with the same `hangar`
command, and editors do too. It is for companies, and as much for a small team or a home lab.

**Decided:** it is open source, like the rest of Hangar, and in the same repository.

## In short

- **`hangar-server`** knows who people are, what they may do, and where each bay is. It passes connections on.
- **Each bay has a host process of its own**, which dials out to the server. On a plain machine, a service makes room for them. In
  Kubernetes, a pod runs the same process. The server sees no difference, besides that it makes the pod itself.
- **The bay, its environments, the agent and its protocol stay as they are.**
- **Its bays are VMs**, in Kubernetes as well, where they run in a pod without any privileges. A cluster can also have container bays, for
  nodes without `/dev/kvm`.
- **Accounts are Hangar's own, or the company's** (OIDC), or both.
- **It can be small:** a Compose file with the server and its Postgres, and one machine for bays, which can be the same.

```
 hangar, editor ──HTTPS──▶ hangar-server ◀──HTTPS── a machine: its service, and a process for each bay
                            │   │        ◀──HTTPS── a pod: the process of one bay
          company's sign-in ┘   └ Postgres
```

## Using it

**Built.**

```sh
hangar login https://hangar.example.com --name server1    # and any number of others
hangar use server1                         # what commands are about from now on
hangar bay create work --type vm
hangar create api
hangar shell api                           # as with a bay on this computer
hangar use local                           # this computer again
hangar list --server server1               # for one command
hangar servers                             # those signed in to, and which is in use
hangar logout server1
```

**Decided:** the command knows this computer, as `local`, and any number of servers that the person signed in to. `hangar use` chooses
between them. Other computers are still for `ssh`.

- **What counts:** `--server`, then `HANGAR_SERVER`, then what `hangar use` chose, then `local`. So nothing changes for people without
  a server. The variable is for a terminal that is to stay with one server whatever others do.
- **Each command is about one of them.** `hangar list` shows the bays of the one in use, and names have to differ only within it.
- **`hangar login`** also switches to the new server, and says so.
- **Before deleting,** the question names the server, as someone may have forgotten which is in use.
- **Editors and scripts** say `--server` each time, `local` included. Otherwise what they work with would change when the person types
  `hangar use` somewhere. `hangar servers --json` tells them which there are.

Administrators use the command as well, with `hangar admin`, or [the web interface](#the-web-interface).

## Setting it up

**Built.** No builds are published yet, so all of it is built from source.

1. **The server:** [`deploy/compose.yaml`](../deploy/compose.yaml) has it and its Postgres, and says what to fill in. The server's log
   says how the first administrator signs in.
2. **A machine for bays:** Linux with systemd and `/dev/kvm`, which can be the one that the server is on. `/opt/hangar` needs
   `hangar-host` and `hangar-krun`, and beside them the agent and the kernel as `hangar-agent-ARCHITECTURE` and
   `hangar-kernel-ARCHITECTURE`, where that is `aarch64` or `x86_64`. Best have `/var/lib/hangar` be on XFS or Btrfs: bays then share what
   they have from their templates, and can be [backed up](#backups) while they run.
3. `hangar admin host add NAME` prints a command, `hangar-host join …`, to run there as `root`. Its code works once, for a day.
4. [`deploy/hangar-host.service`](../deploy/hangar-host.service) goes to `/etc/systemd/system`, and is enabled there.
5. **People:** `hangar admin user add NAME` prints a code to pass on, with which its owner signs in.

In a Kubernetes cluster, [a chart](#setting-up-a-cluster) does all of this but the last step.

To try Hangar on a computer without all that, `hangar-host run --unconfined --data FOLDER` runs bays as whoever starts it, on a Mac too.
They end with it.

## The parts

### The server

**Built.** One program, and the only one that uses the database. **Decided:** that is Postgres, for everyone. There is a Compose file with both,
and a Helm chart for Kubernetes. Whoever runs a server instead of using `ssh` can run that. The server has:

- **An API** over HTTPS, `/api/v1`, for the command and the web interface. Unlike the agent's protocol, it is
  versioned, and may only gain things, as people update when they like.
- **The web interface**, whose files the program has in it.
- **The list of bays:** whose each is, where, and what its host last reported.
- **Requests to hosts,** each with one answer. The bay's host knows best how the bay is, so the server keeps no wish of its own beside
  that. Only for making and removing a bay does it remember that it isn't done. What it was making when it ended, it removes, and a
  host that wasn't there for a removal does it once it is back.
- **Connections**, which it passes on without reading them.

If the server is down, bays go on running, and terminals in them too. Nobody can connect until it is back.

### Hosts

**Built.** Each bay has a process of its own, `hangar-host`, which dials out to the server and needs no open port. It has a token that is
only for this bay. It keeps one connection for what the server wants. For each connection to the bay, it then opens another, and the
server joins the two:

1. `hangar shell api` asks the server for a connection to the bay.
2. The server checks that the person may have one, and tells the bay's host.
3. The host dials back, starts the bay if it has to, and connects that to the bay's socket.
4. The command and the agent talk as they do without a server. The command brings its own agent there too.

Point 4 is worth a lot: neither the server nor hosts have to be of the same version as anyone's command. All of it is
WebSockets, which get through company proxies. One each is simpler than many in one, and none holds up the others. So far, the
command and hosts don't use a proxy that `HTTPS_PROXY` names.

### The web interface

**Built.** It is at the server's address, for browsers, with nothing to set up. The program has it only if the pages were built before it:

```sh
(cd web && npm ci && npm run build)    # needs Node.js 22 or later
cargo build --release -p hangar-server
```

`deploy/build.sh` puts them into the server's image too if they were built before it. It doesn't build them itself yet. Without them, the
server says so in place of its pages, and is otherwise the same.

- **Everyone** sees their bays there, with what these use of their size and of the person's limits. They create, start, stop, resize,
  rebuild, back up, restore and delete them, change their password, and link the company's account.
- **Administrators** also have everyone's bays, hosts, people and teams, limits, templates, backups and the record, as the audit log. They
  can do all that `hangar admin` can.
- **Decided:** it has no terminal and no editor. It shows the command that opens a terminal.
- **It is up to date by itself.** The server tells a page when bays change, and the page then asks for what it shows. What takes a while
  goes on while the person does something else, with its progress at the bottom of the window.
- **Signing in** gives the browser a session like that of the command, though as a cookie, which no script can read and which the browser
  doesn't send for other sites. It can't open connections to bays. The server refuses what a page of another site asks for, and has
  browsers load nothing from elsewhere and show its pages in no other page. With HTTPS, the cookie has the prefix `__Host-`.
- **Behind a proxy,** `--proxy` has to be set, as for the command, and `--address` be what people type.
- **Browsers** have to be from 2024 or later. It has been tried only with Chrome so far.
- **It is written with React** in [`web`](../web). The types of the API come from those in Rust, and a test keeps them the same.

To work on it, `cargo run -p hangar-server --example sample` starts a server with people, hosts and bays that are only pretended, for which
it needs Docker. `npm run dev` in `web` then shows the pages as they are changed, at `http://127.0.0.1:5173`.

## Plain machines

**Built.** `hangar-host run` is a systemd service that makes room for bays: it prepares templates, and gives each bay a folder, a user and
a unit of its own. Then it has no part in it. Bays go on when it ends or is replaced, and take a new version when they next stop.

- **Placement:** the machine with the most memory that isn't promised to a bay. The bay stays there, as its disks do, until an
  administrator [moves](#moving-bays) it.
- **Size:** 4 GB of memory, 4 processors and 100 GB of disk unless the person says otherwise, and at most half of the machine's memory and
  disk. A bay takes only what it uses of its memory and disk, so the machine can promise more than it has.
- **Confinement:** libkrun says that a VM's process is to be confined by the system, as a guest that breaks out has what the
  process has. So it has a user without privileges that only this bay has, and besides:
  - It sees its own folder and the templates, no other bay's, and no home. It can change only its own.
  - `/dev/kvm` is its only device. Which system calls it may make is limited, and so is its memory, to a bit more than the bay's.
  - It can't connect to private networks or the machine itself, nor listen on a port. `--allow` names networks that bays may reach all
    the same. The machine's own servers for DNS are always allowed, on all their ports.
  - It reaches Hangar's server through a socket that leads nowhere else.
- **It checks this when it starts,** from inside such a unit. Where the network turns out to be open, it runs no bays.
- **Container bays** are privileged with Docker, so whoever has one can become `root` on the machine. An administrator can
  allow them, for a team that trusts each other. They are off by default. **Proposed**, and until then all bays are VMs.
- **Disks** are on one machine. If it breaks, its bays are gone unless they are [backed up](#backups).

### Moving bays

**Built.** `hangar admin bay move ana/work [HOST]` moves a bay to another machine, or to the one with the most room.
`hangar admin host close NAME` has a machine get no new bays, and with `--move-bays` moves those that it has, as before it is updated or
taken away. `hangar admin host open NAME` ends that.

- **The bay is stopped while it is copied,** and nobody can use it until that is over. It starts again if it ran before.
- **Its files go through the server,** from one bay's host to the other's, as machines need not reach each other. Only what is on the
  disks is sent, not what they could hold.
- **The other machine gets a bay of its own,** with a new token, which takes the place of the first once all is there and it has started.
  Whatever fails before that, the bay goes on where it was. If the server itself ends meanwhile, the bay is there too, but stopped.
- **Both machines need the same kind of processor,** as a bay's programs are for one.
- **In a cluster** there is nothing to move: Kubernetes finds a node for the bay at each start.

## Kubernetes

**Built.** The server makes, for each bay, a **StatefulSet** of one pod, a **volume** and a secret with the bay's token. Stopping a bay
sets the pods to none, and keeps the volume. The server needs a role in one namespace, and no resource types of its own, so no rights
over the cluster.

| | VM bay | Container bay |
|---|---|---|
| The pod | Not `root`, no capabilities, no privileges | `root` in a user namespace of its own (`hostUsers: false`), so nobody outside |
| Pod Security Standard | `restricted`, the strictest | `privileged`, by name: it adds capabilities, though they count only in the pod |
| Shares the node's kernel | No | Yes |
| Needs on nodes | `/dev/kvm`, handed out by a device plugin | Kubernetes 1.33, containerd 2.1 with `cgroup_writable` for a runtime class |
| In the chart | `bays.types: [vm]`, as it is by default | `bays.types: [container]`, or both |

- **The pod** runs `hangar-host` for its bay, as a plain machine does. For a container, there is no Docker that it could ask, so it makes
  that itself, within the pod: with namespaces, a control group with the bay's limits, and folders on the volume as its system and
  data. If the node ignored `hostUsers`, the pod would be the node's `root`. It checks that first, and then runs nothing.
- **Hosts connect to a port of their own,** which offers nothing for people. The server makes its certificate itself, and gives it to pods.
- **Templates** are prepared by one pod for each type, and bays get them through the server. Bays never get one from another bay: who has
  broken out of theirs could change what others start from. If that pod isn't there, a bay prepares its own.
- **Stopping:** a bay that was shut down from inside keeps its pod for 5 minutes, as it starts sooner with one.
- **When a pod doesn't start,** the person who waits is told why, in the words of Kubernetes: that no node has room, or an image is missing.

What follows from a pod per bay:

- **Moving:** a pod can't move while it runs. When a node is drained or updated, its bays stop properly, and start elsewhere when they are
  next used, in seconds, with their files but without what ran in them. People have to be told before.
- **New versions** of what is in the pod come with the bay's next start, and so does another size. An upgrade of the chart ends no bay.
- **Memory:** a pod that reserves all that it may use is wasteful, as bays mostly wait. Reserving little and allowing much
  fits more on a node, but when it is full, Kubernetes ends pods. The administrator chooses the ratio, with `bays.requestedMemory`.
- **Volumes:** a node can have only so many: by default 16 on Google's and Microsoft's clouds and 39 on Amazon's, unless the
  driver says otherwise. That, rather than memory, may limit bays per node. They are also bound to one zone.
- **Disk:** a volume has the size that the person asks for, and can grow if its storage class allows that. A VM is kept to a bit less, as
  a full volume would harm its files. A container is kept only to what the storage class enforces, which one of folders on nodes doesn't.
- **Network:** a bay in a pod could reach the cluster's API and other pods. The chart has a policy that allows only the internet, the
  port for hosts and DNS, and what the administrator adds. Not every cluster enforces policies, so each pod checks that the API can't be
  reached before its bay starts. `networkPolicy.check` turns that off.

### Setting up a cluster

1. `PUSH=1 deploy/build.sh REGISTRY VERSION` builds the two images and pushes them to your registry.
2. **Values** for [`deploy/chart`](../deploy/chart), whose [`values.yaml`](../deploy/chart/values.yaml) explains all of them. The least is:

   ```yaml
   address: https://hangar.example.com
   images:
     server: REGISTRY/server:VERSION
     bay: REGISTRY/bay:VERSION
   database:
     secret: hangar-database     # its key `address` has the Postgres address; or own.enabled: true
   ingress:
     enabled: true
     tlsSecret: hangar-certificate
   ```

3. `helm install hangar deploy/chart --namespace hangar --create-namespace --values values.yaml`. What it writes says how the first
   administrator signs in, and how to have the cluster insist on the namespace's standard.
4. **For VM bays,** nodes need `/dev/kvm`. The chart brings a small plugin that hands it out. If not everyone may use the device on nodes,
   `kvm.groups` needs its group there.
5. **For container bays,** nodes need a runtime class whose control groups can be written to. In the configuration of containerd 2.1:

   ```toml
   [plugins.'io.containerd.cri.v1.runtime'.containerd.runtimes.bay]
     runtime_type = "io.containerd.runc.v2"
     cgroup_writable = true
   [plugins.'io.containerd.cri.v1.runtime'.containerd.runtimes.bay.options]
     SystemdCgroup = true
   ```

   A `RuntimeClass` with the handler `bay` makes it known, and `bays.containerClass` names that. Many managed clusters don't let that be
   changed on their nodes. The storage has to support mounts with other user IDs, as the kernel's usual file systems do.

### Where VM bays can run

| Cluster | `/dev/kvm` |
|---|---|
| Own machines | Yes. If they are VMs themselves, nested virtualization has to be on, which costs speed |
| Google (GKE) | On node pools made with nested virtualization. Its documentation asks for privileged pods. **To be tried** with a device plugin |
| Amazon (EKS) | On bare metal, and on newer Intel types (such as M7i, M8i) with nested virtualization. Reports differ on whether managed node groups pass that on. **To be tried** |
| Microsoft (AKS) | On sizes with nested virtualization, where Microsoft describes KubeVirt, which needs the same. **To be tried** |
| No such nodes | Container bays |

## People

**Decided:** there are accounts of Hangar's own, as not everyone has a provider such as Entra.

What both kinds share, of which the right to connect to someone's bay is still **proposed**:

- **An account is one thing,** and how someone signs in to it another. So it can have a password, a provider, or both, and
  bays, teams and limits don't depend on which.
- **Sessions** are kept in the server, so that ending one works at once. Turning off an account ends all of its, and its connections. One
  that isn't used for 30 days ends too.
- **There is always an administrator** who can sign in. The server refuses to turn off, remove or demote the last one.
- **A bay belongs to one person.** All in it can become `root` and see everything, so sharing a bay is trusting someone with all
  of it. Sharing with named people can come later.
- **Administrators** see all bays, and can stop and remove them. Connecting to someone's bay is to be a separate right, off by
  default. An administrator could use a code for a new password themselves, and get into that person's bays. The person's own password
  doesn't work then, and [the record](#the-record) has who made the code, and from where it was used.
- **An account that has bays** can be turned off, but not removed before someone decides about the bays.
- **Teams** are for [limits](#limits). Each person is in one at most, so that it is clear whose a bay counts as.

### Hangar's own accounts

**Built**, except a second factor.

- **`hangar login`** asks for the name and password in the terminal. So it needs no web page, and works over SSH.
- **New people:** an administrator adds a name, and gets a code that works once, for three days, to pass on. Its owner chooses the
  password with it, so nobody else ever knows it. A forgotten password is replaced the same way. The server sends no email.
- **The first administrator** gets such a code from the server's first start. There is no default password. When all are locked out,
  `hangar-server recover NAME`, run where the server is, gives another.
- **Passwords** have at least 15 characters, and no rules on which, as NIST asks for when there is nothing besides. Common ones are
  refused. They are kept as Argon2id hashes.
- **Guessing** is slowed down: after 5 failures for an account and 20 for an address, each doubles the wait, up to a minute.
- **A second factor** (codes of an app) comes with the later steps, and so do passkeys in the web interface. These are only for servers
  with a domain name, as the standard demands one.

### A company's accounts

**Built,** and tried with Keycloak. Okta, Entra and Google are **to be tried**.

At the provider, the server is a confidential web application that may send people back to `https://hangar.example.com/sign-in/return`.
Its ID and secret go into the server's settings, as `HANGAR_OIDC_ISSUER`, `HANGAR_OIDC_CLIENT` and `HANGAR_OIDC_SECRET`, or `oidc` in the
chart. A server has one provider.

- **Any OIDC provider** will do: Okta, Entra, Google, or Keycloak, which a home lab may run too. GitHub isn't one, and gets a small part of
  its own if wanted. Someone is known by the provider's ID for them, never by their name or email address, which can be given to someone
  else.
- **`hangar login`** opens the browser. The provider sends that to the server, and the server sends it on to a port on `localhost`, where
  the command waits, with a code that works only for this command. Without a browser, as over SSH, the command shows a link, and the
  person pastes the code from the page. The usual way for that, typing a short code from the terminal into a web page, is what much
  phishing now uses, and companies are advised to block it.
- **An account is made** at the first sign-in with `HANGAR_OIDC_ADD_PEOPLE`, for everyone whom the provider lets use the server. So with
  Google, for example, the application has to be one for the company only. Otherwise an administrator adds a name, whose owner signs in
  with the code and `--link`.
- **An account that is there** is linked by its owner, who is signed in to it, with `hangar login ADDRESS --link`. The same name isn't
  enough: until then, who has that name at the provider is turned away.
- **Leaving:** the provider is asked again every hour, so someone who left the company is out by then. While it can't be reached, people
  stay signed in for a day. That is also how long a session lasts with a provider that gives no refresh tokens. SCIM can come later.
- **Teams and administrators** can follow groups, with `hangar admin team add NAME --group GROUP` and `HANGAR_OIDC_ADMINS`. A person who is
  in the groups of several teams is in the first one by name.
- **Passwords can be turned off** for all but those in `HANGAR_PASSWORDS_FOR`, who are for when the provider is down. The last
  administrator with a password stays one, whatever their groups are.

## Certificates

**Built.** The command sends passwords and sessions, so it uses HTTPS. The certificate is for the administrator to provide: as files,
which the server reads again every hour, or by a proxy before the server, such as Caddy. The command and hosts trust what their system trusts, so a company or a home lab can use an
authority of its own. Without HTTPS, `hangar login` refuses unless told otherwise, as for a network that is encrypted already.

## Limits

**Built.** There are none until an administrator sets them:

```sh
hangar admin limit set --bays 3 --memory 16G --cpus 8 --disk 200G    # for each person
hangar admin limit set --user ana --bays 10                          # for one person instead
hangar admin team add core
hangar admin user team ana core
hangar admin limit set --team core --memory 128G                     # for all in the team together
hangar admin limit set --unused 8h                                   # when bays are suspended
hangar admin limit list                                              # with what is used of them
```

- **Bays count with all that they may use,** and also while they are stopped. So a bay that was allowed once always starts.
- **A lower limit** takes nothing away. The person can't get more until they are below it.
- **Suspending what nobody uses:** a bay is unused when nobody is connected to it, and all in it takes less than 1% of a processor. So an
  agent that goes on by itself keeps its bay running, and so does a terminal that someone left open. An idle bay with a database and a
  web server took 0.24%. It [goes on where it was](architecture.md#suspending) when it is next used. The team's time counts before
  everyone's, and the person's own before that.
  - Its memory takes space on the machine's disk meanwhile, which doesn't count towards the disk that a limit allows.
  - In a cluster, it is stopped instead, so terminals and other programs in it end: the node that it is next on may have another processor.
    So it is on a machine if suspending fails, as when the disk is full.
  - People can do so themselves: `hangar bay suspend`, or the button. When a machine shuts down, its bays are stopped, as writing all of
    their memory could take longer than it waits.
- **Which types** of bays there are is a setting of the cluster.

## Templates

**Built.** Bays are made from Hangar's own templates, or from any image that can start systemd. Administrators can give images names:

```sh
hangar admin template set node registry.example.com/team/node-bay:3    # a new name, or another image for it
hangar template list                                                   # what everyone can use
hangar bay create work --type vm --from node
```

- **Another image** under a name is for new bays, and for older ones when their owner rebuilds them.
- **Prepared once** for each host, or in a cluster once for all, when the first bay needs it.
- **Private registries:** `HANGAR_REGISTRIES` is a file with logins, as `docker login` writes it, or `templates.registries` in the chart. The
  server reads it anew each time, so a login that lasts only for hours, such as Amazon's, can be replaced there. Helpers that Docker asks
  for logins aren't supported.
- **Who can use the logins:** they are only for images that an administrator named. Someone who types the name of a private image gets
  nothing, as they may not be allowed what the server is. The host that prepares the template gets the login, and bays' own hosts don't.
- **A registry in a private network** has to be allowed on hosts with `HANGAR_ALLOW`, or `networkPolicy.allow` in the chart. Bays can reach it
  then too.
- **Only these:** with `HANGAR_ONLY_NAMED_TEMPLATES`, or `templates.onlyNamed`, people can use nothing else. Hangar's own have to be named
  then too, as in `hangar admin template set ubuntu ubuntu`.

## The record

**Built.** The server records who did what, when and from where: signing in and failing to, every change to people, hosts and bays, and
who connected to which bay, once an hour for each session. `hangar admin record` lists it, and `--json` is for passing it on.

- **What someone did in a bay** isn't in it. The person is `root` there, so no record made inside could be relied on.
- **Each entry is written together with the change** that it tells of, so there is none without the other.
- **It is kept for a year,** or for as many days as `HANGAR_KEEP_RECORD` says. Nobody can change it with Hangar, but who has the database can.

## Backups

**Built.** With `HANGAR_BACKUPS`, or `backups.enabled` in the chart, the server backs up each bay once a day, unless it hasn't run since the
last time. People list, make and delete backups of their own bays with `hangar backup`, and administrators everyone's with
`hangar admin backup`. `hangar admin bay list` says when each bay had its last one.

- **Restoring makes a new bay,** beside the first or in its place once that is deleted. It counts towards its owner's limits like any other.
  When a machine broke: `hangar admin bay remove` and `hangar admin backup restore` for each of its bays, and `hangar admin host remove`.
- **The last 7 of each bay are kept,** and those of a bay that was deleted for 30 days. Settings change both, and how often there is a new one.
- **Hangar doesn't encrypt them,** and all that people had in their homes is in them. So the storage should, and few should have access to it.
- **The server's database** knows whose backups they are. It needs a backup of its own, as with `pg_dump`.

**On plain machines** they go to a folder or to storage like S3, Google's or Azure's. The bay's host sends them through the server, packed and
with a checksum, so machines need no access to the storage.

- **A bay that runs goes on.** Its host copies the disks at one moment, as if the power had failed just then, and sends the copy. That needs
  a file system on the machine that can copy files at once: XFS or Btrfs, and not ext4.
- **On another file system,** only a bay that is stopped can be backed up, and it can't start until that is over. One that never stops gets no
  backup by itself, which the server's log says. A limit with `--unused` suspends those that nobody uses.

**In a cluster** they are `VolumeSnapshot`s, which most storage of clouds has. It needs the snapshot controller and its kinds of objects, and a
storage class whose driver makes snapshots. The cluster keeps them, so they are as safe as that makes them. A bay that is restored with
another name still has the old one as its host name.

## Monitoring

**Built.** With `HANGAR_LISTEN_METRICS`, or `metrics.enabled` in the chart, a company's own monitoring reads `/metrics` as Prometheus does: which
hosts are connected and how much of their memory is promised, and for each bay whether it runs, what it uses of what it may use, and when it
had its last backup. Bays tell what they use twice a minute.

- **It has a port of its own,** for a private network. It isn't encrypted and asks for no login, and tells the names of people and bays.

## Options that were looked at

| Question | Proposed | Instead of |
|---|---|---|
| Pods | StatefulSet and volume | **Agent Sandbox**, a Kubernetes project for this: stops and starts pods, keeps warm ones ready. Its API is still beta and it has to be installed for the whole cluster. What it adds helps short-lived sandboxes most. Worth another look later |
| | | **KubeVirt**: a whole platform for VMs, with an installation of its own. We need one process in a pod |
| | | **Kata Containers**: makes the pod itself a VM, which has to be set up on nodes. Possible later for container bays, where it is there, as on AKS |
| | | **Sysbox**: like a user namespace, which Kubernetes now has itself |
| Reaching bays | Through the server | **WireGuard** as in Coder, or **iroh**: direct and quicker, but they need UDP, and a relay for where that is blocked. Can be added for speed |
| | | **`kubectl exec`**: only for Kubernetes, and all goes through its API server |
| | | **SSH to the server**: needs keys or certificates, and an SSH port. Not needed when `hangar` signs in itself |
| Database | Postgres | **SQLite** for small set-ups: one program less for them, but two databases to write and test for, and a move to the other when a set-up grows |
| Own accounts | In the server | **A provider that comes with it**, such as Keycloak or Dex: all sign-ins would work alike, but it is a second server to run and secure |
| Pods or VMs from the cloud's own API | Neither | v1 found one cloud VM per environment slow and wasteful. Kubernetes can add nodes itself |

Gitpod left Kubernetes in 2024 after six years. Much of its trouble was starting new environments within seconds: large images,
slow volumes, nodes that came too late. Bays live for months, so that matters less. What does apply to us: bursts of
processor use, busy neighbours on a disk, and volumes bound to a zone. It also had to build its own user namespaces, which
Kubernetes has had by default since 1.33.

## Order of work

Each step ends with something usable:

1. **One machine. Built.** The server and its Compose file, Hangar's own accounts, `hangar login`, and VM bays on a host beside it, confined and kept apart. This
   is what a home lab or a small team needs.
2. **Kubernetes. Built.** VM bays in pods, container bays in user namespaces, and a Helm chart. It is still to be tried on each of the
   three clouds.
3. **Companies: built.** OIDC, teams, limits, the record, suspending what nobody uses, own templates.
4. **Several machines. Built.** A new bay goes to the one with the most room, bays can be moved, and all are backed up, in a cluster too.
5. **The web interface. Built.**
6. **Later.** A second factor and passkeys, several servers at once, web pages of a bay in the browser, SCIM, direct connections, sharing
   a bay.

**Decided:** Kubernetes comes before several machines.

**Before anyone relies on it,** VM bays have to be tried on x86-64, which most servers are.

## What has been tried

In December 2026, on Kubernetes 1.37 (k3s) in an arm64 Linux VM, so slower than on real machines:

- **A VM bay** in a pod under the `restricted` standard, with Hangar as it is: Ubuntu with systemd, an environment, `docker run`.
  Starting the pod and the bay took 4.5 s, of which the pod took 0.6 s.
- **Replacing the pod** on the same volume kept the bay's files and installed system.
- **A container bay** with `hostUsers: false`, not privileged: Ubuntu and Rocky Linux with systemd, environments with networks, limits
  and freezing, and `docker run`.
- **When a container bay's memory runs out,** the kernel ended its systemd too, and so the bay. All in a pod starts with the same score
  for that, which can only be raised, so what people run now has a higher one.
- **Times:** the first bay took 12 to 16 s as a container and about 2 minutes as a VM, of which most was the template. A stopped bay with a
  new pod took 3 s as a container and 4 to 6 s as a VM. A command took about 0.1 s.
- **Restarting the server** and upgrading the chart ended nothing in bays. A bay whose pod was deleted, as when a node is drained, came back
  with its files at its next use.
- **Cost:** a pod whose bay had little to do took 1% of one processor, and about 620 MB of memory after use, mostly what its VM of 2 GB
  kept of files.

**Step 1**, on arm64 Linux and a Mac:

- **A confined bay:** neither it nor its VM's process reached the machine's own services, Docker's socket, other bays' folders or
  private networks. The internet and DNS worked. Killing the service left the bay and its programs running. Removing a bay left nothing.
- **The bay's network router** (`gvproxy`) takes requests from the bay, such as to open a port on the machine, unless it is told to ask for
  a token. Bays don't have it.
- **Through the server,** a command in a VM bay took 19 ms, and 12 ms without it, with all on one Mac and without encryption. Output came
  at 780 MB/s instead of 1130 MB/s.

**Step 4**, on arm64 Linux and a Mac:

- **Backups** in a folder, in storage like S3 (RustFS), and as snapshots of volumes with TopoLVM, of VM and container bays that ran and that
  didn't. Real S3, and Google's and Azure's storage, are untried.
- **On one Mac,** with builds that weren't optimized, a bay with 580 MB took 3.5 s to back up and 4 s to restore. The backup took 266 MB.

## Sources

- Kubernetes: [user namespaces](https://kubernetes.io/docs/concepts/workloads/pods/user-namespaces/),
  [resizing pods in place](https://kubernetes.io/blog/2025/12/19/kubernetes-v1-35-in-place-pod-resize-ga/),
  [volumes per node](https://kubernetes.io/docs/concepts/storage/storage-limits/),
  [Agent Sandbox](https://github.com/kubernetes-sigs/agent-sandbox),
  [writable control groups in a pod](https://dev.to/mhmtarif/sandboxes-in-kubernetes-without-privileged-cgroupwritable-and-hostusers-false-1jbf)
- `/dev/kvm`: [GKE](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/nested-virtualization),
  [EC2](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/amazon-ec2-nested-virtualization.html) and
  [EKS](https://github.com/aws/containers-roadmap/issues/2784), [AKS](https://blog.aks.azure.com/2026/02/06/kubevirt-on-aks),
  [the device plugin](https://github.com/squat/generic-device-plugin)
- [libkrun's security model](https://github.com/containers/libkrun/blob/main/docs/security-model.md)
- [Gitpod on leaving Kubernetes](https://ona.com/stories/we-are-leaving-kubernetes)
- Coder: [architecture](https://coder.com/docs/admin/infrastructure/architecture), [networking](https://coder.com/docs/admin/networking),
  [Docker in workspaces](https://coder.com/docs/admin/templates/extending-templates/docker-in-workspaces)
- Signing in: [NIST on passwords](https://pages.nist.gov/800-63-4/sp800-63b/authenticators),
  [OWASP on storing them](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html),
  [passkeys](https://www.w3.org/TR/webauthn-3/), [RFC 8252](https://datatracker.ietf.org/doc/html/rfc8252),
  [phishing with device codes](https://www.okta.com/blog/threat-intelligence/device-code-phishing--it-s-phishing-with-dynamite/)
