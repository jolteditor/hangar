# A shared server

Nothing of this is built. All of it is **proposed**, except what is marked as **decided**. It adds to
[the architecture](architecture.md), whose words it uses.

People sign in to a server, and get bays on its machines or in a Kubernetes cluster. They use them with the same `hangar`
command, and editors do too. It is for companies, and as much for a small team or a home lab.

**Decided:** it is open source, like the rest of Hangar. It is to be in the same repository.

## In short

- **`hangar-server`** knows who people are, what they may do, and where each bay is. It passes connections on.
- **A host** holds bays and dials out to the server. On a plain machine, one host has many bays. In Kubernetes, **each
  pod is a host with one bay**. The server sees no difference, besides who makes the host.
- **The bay, its environments, the agent and its protocol stay as they are.**
- **VM bays are the usual type**, in Kubernetes as well. They run in a pod without any privileges, which has been tried.
- **Accounts are Hangar's own, or the company's** (OIDC), or both.
- **It can be small:** a Compose file with the server and its Postgres, and one machine for bays, which can be the same.

```
 hangar, editor ──HTTPS──▶ hangar-server ◀──HTTPS── host: a machine ── bay, bay, bay
                            │   │        ◀──HTTPS── host: a pod ────── bay
          company's sign-in ┘   └ Postgres
```

## Using it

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

Until there is a web interface, administrators use the command as well: `hangar admin user add ana`, for example.

## The parts

### The server

One program, and the only one that uses the database. **Decided:** that is Postgres, for everyone. There is a Compose file with both,
and a Helm chart for Kubernetes. Whoever runs a server instead of using `ssh` can run that. The server has:

- **An API** over HTTPS, `/api/v1`, for the command now and a web interface later. Unlike the agent's protocol, it is
  versioned, and may only gain things, as people update when they like.
- **The list of bays**, and what each should be: running or stopped, its size, its owner. It compares that with what hosts
  report, again and again, and corrects differences. So a lost message costs a few seconds, and nothing has to be replayed.
- **Connections**, which it passes on without reading them.

If the server is down, bays go on running, and terminals in them too. Nobody can connect until it is back.

### Hosts

A host dials out to the server and needs no open port, as v1's workers did. It keeps one connection for what the server wants.
For each connection to a bay, it then opens another, and the server joins the two:

1. `hangar shell api` asks the server for a connection to the bay.
2. The server checks that the person may have one, and tells the host.
3. The host dials back, and connects that to the bay's socket.
4. The command and the agent talk as they do today. The command still brings its own agent.

Point 4 is worth a lot: neither the server nor hosts have to be of the same version as anyone's command. All of it is
WebSockets, which get through company proxies. One each is simpler than many in one, and none holds up the others.

## Plain machines

`hangar-host` is a systemd service, installed with a token that works once. It uses what `hangar` uses today to run bays. The
server can be on the same machine, which is all that a small set-up needs.

- **Placement:** the machine with the most memory to spare, among those that fit. The bay stays there, as its disks do.
- **Confinement:** libkrun says that a VM's process is to be confined by the system, as a guest that breaks out has what the
  process has. So each bay gets a systemd unit with a user of its own, no privileges, only `/dev/kvm`, limits on memory and
  processors, and no way into the company's network unless allowed. That is what a pod is in Kubernetes.
- **Container bays** are privileged with Docker, so whoever has one can become `root` on the machine. An administrator can
  allow them, for a team that trusts each other. They are off by default.
- **Disks** are on one machine. If it breaks, its bays are gone unless they are backed up. Until Hangar can do that, it is for the
  administrator's own backups of the machine.

## Kubernetes

The server makes, for each bay, a **StatefulSet** of one pod and a **volume**. Stopping a bay sets it to none, and keeps the
volume. It needs a role in one namespace, and no resource types of its own, so no rights over the cluster.

| | VM bay | Container bay |
|---|---|---|
| The pod | Not `root`, no capabilities, no privileges | `root` in a user namespace of its own (`hostUsers: false`), so nobody outside |
| Pod Security Standard | `restricted`, the strictest | `privileged`, by name: it adds capabilities, though they count only in the pod |
| Shares the node's kernel | No | Yes |
| Needs on nodes | `/dev/kvm`, handed out by a device plugin | Kubernetes 1.33, containerd 2.1 with `cgroup_writable` for a runtime class |
| Needs in Hangar | Nothing | Two small changes in the agent |
| **Tried** (k3s 1.37, arm64) | Yes, Docker included | Yes, Docker included, with those two changes |

A pod has two containers: one is the bay, the other dials out to the server, and only that one has its token. The token is
the pod's own from Kubernetes, which the server can verify, so there is none to hand out.

What follows from a pod per bay:

- **Moving:** a pod can't move while it runs. When a node is drained or updated, its bays stop properly and start elsewhere,
  in seconds, with their files but without what ran in them. People have to be told before.
- **New versions** of what is in the pod come with the bay's next start. The agent needs none, as today.
- **Memory:** a pod that reserves all that it may use is wasteful, as bays mostly wait. Reserving little and allowing much
  fits more on a node, but when it is full, Kubernetes ends pods. The administrator chooses the ratio.
- **Volumes:** a node can have only so many: by default 16 on Google's and Microsoft's clouds and 39 on Amazon's, unless the
  driver says otherwise. That, rather than memory, may limit bays per node. They are also bound to one zone.
- **Network:** a bay in a pod could reach the cluster's API and the node. A network policy that allows only the internet, and
  what the administrator adds, stopped that. The server installs one.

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

What both kinds share:

- **An account is one thing,** and how someone signs in to it another. So it can have a password, a provider, or both, and
  bays, teams and limits don't depend on which.
- **Sessions** are kept in the server, so that ending one works at once. Turning off an account ends all of its.
- **There is always an administrator** who can sign in. The server refuses to turn off, remove or demote the last one.
- **A bay belongs to one person.** All in it can become `root` and see everything, so sharing a bay is trusting someone with all
  of it. Sharing with named people can come later.
- **Administrators** see all bays, and can stop, resize and remove them. Connecting to someone's bay is a separate right, off by
  default, and is recorded.
- **An account that has bays** can be turned off, but not removed before someone decides about the bays.

### Hangar's own accounts

- **`hangar login`** asks for the name and password in the terminal. So it needs no web page, and works over SSH.
- **New people:** an administrator adds a name, and gets a code that works once, for three days, to pass on. Its owner chooses the
  password with it, so nobody else ever knows it. A forgotten password is replaced the same way. The server sends no email.
- **The first administrator** gets such a code from the server's first start. There is no default password. When all are locked out,
  `hangar-server recover NAME`, run where the server is, gives another.
- **Passwords** have at least 15 characters, and no rules on which, as NIST asks for when there is nothing besides. Common ones are
  refused. They are kept as Argon2id hashes.
- **Guessing** is slowed down after each failure, for the account and for the address it comes from. v1 lacked that.
- **A second factor** (codes of an app) comes with the later steps. Passkeys come with the web interface, and only for servers with a
  domain name, as the standard demands one.
- **Teams** are made by administrators.

### A company's accounts

- **Any OIDC provider:** Okta, Entra, Google, or Keycloak, which a home lab may run too. GitHub isn't one, and gets a small part of its
  own if wanted. Someone is known by the provider's ID for them, never by their email address, which can be given to someone else.
- **`hangar login`** opens the browser, which hands the result to a port on `localhost` (RFC 8252, with PKCE). Without a
  browser, as over SSH, it shows a link, and the person pastes back a code. The usual way for that, typing a short code from the
  terminal into a web page, is what much phishing now uses, and companies are advised to block it.
- **An account is made** at the first sign-in, if the administrator allows it for that provider. To add a provider to an account that
  is there, its owner has to be signed in. The same email address isn't enough.
- **Leaving:** the provider is asked again every hour, so someone who left the company is out by then. SCIM can come later.
- **Teams and administrators** can follow the provider's groups.
- **Passwords can be turned off** for all but administrators named in the server's settings, who are for when the provider is down.

## Certificates

The command sends passwords and sessions, so it uses HTTPS. The certificate is for the administrator to provide: as files, or by a proxy
before the server, such as Caddy. The command and hosts trust what their system trusts, so a company or a home lab can use an
authority of its own. Without HTTPS, `hangar login` refuses unless told otherwise, as for a network that is encrypted already.

## What larger set-ups need besides

- **Limits:** for a person and a team, on the number of bays, processors, memory and disk; and which types, templates and sizes
  there are.
- **Stopping what nobody uses,** after some hours that the administrator sets. A bay starts again when someone connects, as today.
- **A record** of sign-ins, changes, and who connected to which bay when. Not of what they did in it: the person is `root` there, so
  no record made inside could be relied on.
- **Backups** of bays, to storage like S3 for plain machines, and as volume snapshots in Kubernetes.
- **Templates** of the company's own. They are prepared once for each server rather than for each person.
- **Measurements** for its own monitoring, from what `hangar stats` uses.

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

1. **One machine.** The server and its Compose file, Hangar's own accounts, `hangar login`, and VM bays on a host beside it, confined and kept apart. This
   is what a home lab or a small team needs.
2. **Kubernetes.** VM bays in pods and a Helm chart, then container bays in user namespaces. Tried on each of the three clouds.
3. **Companies.** OIDC, teams, limits, the record, stopping what nobody uses, own templates.
4. **Several machines.** Placement and backups.
5. **Later.** The web interface, on the same API. A second factor and passkeys, several servers at once, web pages of a bay
   in the browser, SCIM, direct connections, sharing a bay.

**Decided:** Kubernetes comes before several machines.

**First of all,** VM bays have to be tried on x86-64, which most servers are.

## What has been tried

In December 2026, on Kubernetes 1.37 (k3s) in an arm64 Linux VM, so slower than on real machines:

- **A VM bay** in a pod under the `restricted` standard, with Hangar as it is: Ubuntu with systemd, an environment, `docker run`.
  Starting the pod and the bay took 4.5 s, of which the pod took 0.6 s.
- **Replacing the pod** on the same volume kept the bay's files and installed system.
- **A container bay** with `hostUsers: false`, not privileged: systemd, two environments with networks of their own, and `docker run`,
  also of an image with other users. The agent's two obstacles were `/sys`, which can be mounted there only read-only, and lowering a
  program's out-of-memory score. Whether limits and freezing work there is still to be checked.
- **Cost:** a pod whose bay had little to do took 1% of one processor, and about 620 MB of memory after use, mostly what its VM of 2 GB
  kept of files.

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
