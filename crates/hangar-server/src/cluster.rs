//! Bays in pods of a Kubernetes cluster: the one that the server runs in.
//!
//! A bay is a StatefulSet of one pod, with a volume for its files and a secret for its token. The pod runs what each bay has on a machine
//! as well, the bay's host. A bay that is stopped has no pod.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD as BASE64;
use hangar_link::host::most_memory;
use hangar_types::{BayType, Size};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::kubernetes::{Client, Kind};
use crate::listen::{Certificate, Identity};
use crate::secrets;

/// The user in the pod. Its files belong to it.
const USER: u32 = 1000;

/// On a bay's pod, which describes the pod that was wanted when it was made.
const REVISION: &str = "hangar.dev/revision";

/// On all that belongs to a bay, with its ID.
const BAY: &str = "hangar.dev/bay";

/// What a pod needs besides the memory of a container.
const FOR_HOST: u64 = 512 << 20;

/// Where Hangar is in its image.
const PROGRAM: &str = "/opt/hangar/hangar-host";

/// What a host may use that prepares templates. The VM in which one does so has 2 GB.
const FOR_TEMPLATES: Size = Size { memory: 2 << 30, processors: 4, disk: None };

/// Has the server's own certificate and its key.
const IDENTITY: &str = "hangar-server-identity";

/// On that, with the name that the certificate is for.
const HOST: &str = "hangar.dev/host";

/// How long the bay may take to shut down. Programs in it get 5 s.
const TIME_TO_STOP: Duration = Duration::from_secs(60);

/// How the chart says how pods are to be.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    /// The address at which bays reach this server.
    server: String,
    image: String,
    #[serde(default)]
    image_pull_policy: Option<String>,
    /// The kinds of bays that people can have.
    pub types: Vec<BayType>,
    /// The resource by which nodes hand out `/dev/kvm`.
    device: String,
    /// The runtime class of containers, in which a pod can make control groups.
    #[serde(default)]
    container_class: Option<String>,
    #[serde(default)]
    storage_class: Option<String>,
    /// How large the volume of a bay is if nobody says.
    #[serde(deserialize_with = "bytes")]
    pub disk: u64,
    #[serde(deserialize_with = "bytes")]
    pub most_disk: u64,
    /// And the one with the templates.
    #[serde(deserialize_with = "bytes")]
    templates_disk: u64,
    #[serde(deserialize_with = "bytes")]
    pub most_memory: u64,
    pub most_processors: u8,
    /// What part of a bay's memory and processors is kept free for it.
    requested_memory: f64,
    requested_processors: f64,
    /// Has backups be snapshots of volumes.
    #[serde(default)]
    pub snapshots: Option<Snapshots>,
    /// Whether a pod checks that it can't reach the cluster, before its bay starts.
    check_network: bool,
    /// What else pods are to have, such as `nodeSelector`.
    #[serde(default)]
    pod: Map<String, Value>,
    /// For the groups that own `/dev/kvm` on nodes.
    #[serde(default)]
    groups: Vec<u32>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshots {
    /// The class of the snapshots. The cluster's default if there is none.
    #[serde(default)]
    class: Option<String>,
}

/// How a snapshot is.
pub enum Snapshot {
    /// A volume can be made from it.
    Ready,
    Waiting,
    /// It can't be made, but Kubernetes goes on trying.
    Failing(String),
}

/// A bay as it is to be.
pub struct Wanted<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub owner: &'a str,
    pub bay_type: BayType,
    pub size: Size,
}

/// What a pod is made for.
struct Purpose<'a> {
    /// The volume and the secret have this name.
    name: &'a str,
    /// What its host is to do.
    command: &'a str,
    bay_type: BayType,
    size: Size,
}

/// How a bay's pod is.
#[derive(Debug, Eq, PartialEq)]
pub enum State {
    /// It runs, as it is wanted now.
    Running,
    /// It is on its way, and waits for this.
    Waiting(String),
    /// It can't start, but Kubernetes goes on trying.
    Failing(String),
    /// What is in it ended with an error.
    Failed(String),
    /// It is of an earlier version, or has another size.
    Outdated,
}

pub struct Cluster {
    client: Client,
    pub settings: Settings,
    identity: Identity,
}

impl Cluster {
    pub async fn open(settings: &Path) -> Result<Self> {
        let read = std::fs::read(settings).with_context(|| format!("Couldn't read {}", settings.display()))?;
        let settings: Settings = serde_json::from_slice(&read).with_context(|| format!("Couldn't read {}", settings.display()))?;
        let client = Client::new()?;
        let identity = Self::identity(&client, &settings).await.context("Couldn't get the server's certificate for bays")?;
        Ok(Self { client, settings, identity })
    }

    /// The server's certificate for bays, which stays the same, as bays that run trust it.
    async fn identity(client: &Client, settings: &Settings) -> Result<Identity> {
        let host = hangar_link::Server::new(&settings.server, None)?.host();
        if let Some(secret) = client.get(Kind::Secret, IDENTITY).await?
            && secret["metadata"]["annotations"][HOST] == host
        {
            let value = |key: &str| anyhow::Ok(String::from_utf8(BASE64.decode(secret["data"][key].as_str().unwrap_or_default())?)?);
            return Ok(Identity { certificate: value("tls.crt")?, key: value("tls.key")? });
        }
        let identity = Identity::new(&host)?;
        let secret = json!({
            "metadata": { "annotations": { HOST: host } },
            "type": "kubernetes.io/tls",
            "data": { "tls.crt": BASE64.encode(&identity.certificate), "tls.key": BASE64.encode(&identity.key) },
        });
        client.apply(Kind::Secret, IDENTITY, secret).await?;
        Ok(identity)
    }

    /// What the server proves with to bays that it is the server.
    pub fn certificate(&self) -> Certificate {
        Certificate::Own(self.identity.clone())
    }

    /// Has there be a pod for each kind of bay whose host prepares templates. The answer is their tokens.
    pub async fn prepare_templates(&self) -> Result<Vec<(BayType, String)>> {
        let mut tokens = vec![];
        for bay_type in [BayType::Vm, BayType::Container] {
            if self.settings.types.contains(&bay_type) {
                tokens.push((bay_type, self.prepare_templates_for(bay_type).await?));
            } else {
                self.remove_all(templates(bay_type)).await?;
            }
        }
        Ok(tokens)
    }

    async fn prepare_templates_for(&self, bay_type: BayType) -> Result<String> {
        let name = templates(bay_type);
        let labels = json!({ "app.kubernetes.io/name": name, "app.kubernetes.io/managed-by": "hangar" });
        let token = match self.client.get(Kind::Secret, name).await? {
            Some(secret) => String::from_utf8(BASE64.decode(secret["data"]["token"].as_str().unwrap_or_default())?)?,
            None => {
                let token = secrets::token("host")?;
                self.keep(name, &labels, &token, self.settings.templates_disk, None).await?;
                token
            }
        };
        let requests = json!({ "memory": "256Mi", "cpu": "50m" });
        let spec = self.pod(&Purpose { name, command: "templates", bay_type, size: FOR_TEMPLATES }, vec![], requests);
        let set = json!({
            "metadata": { "labels": labels },
            "spec": {
                "replicas": 1,
                "serviceName": "",
                "selector": { "matchLabels": { "app.kubernetes.io/name": name } },
                "template": { "metadata": { "labels": labels }, "spec": spec },
            },
        });
        self.client.apply(Kind::Set, name, set).await?;
        Ok(token)
    }

    /// Makes all that a new bay needs. Its volume has what is in the snapshot, if there is one.
    pub async fn add(&self, bay: &Wanted<'_>, token: &str, snapshot: Option<&str>) -> Result<()> {
        self.keep(&name(bay.id), &labels(bay.id), token, self.disk(bay), snapshot).await?;
        self.wake(bay).await
    }

    /// Has there be a snapshot of the bay's volume as it is now.
    pub async fn take_snapshot(&self, bay: &str, id: &str) -> Result<()> {
        let mut spec = json!({ "source": { "persistentVolumeClaimName": name(bay) } });
        if let Some(class) = self.settings.snapshots.as_ref().and_then(|snapshots| snapshots.class.as_ref()) {
            spec["volumeSnapshotClassName"] = class.as_str().into();
        }
        let snapshot = json!({ "metadata": { "labels": labels(bay) }, "spec": spec });
        self.client.apply(Kind::Snapshot, &snapshot_name(id), snapshot).await
    }

    pub async fn snapshot(&self, id: &str) -> Result<Snapshot> {
        let snapshot = self.client.get(Kind::Snapshot, &snapshot_name(id)).await?.context("The snapshot was deleted")?;
        let status = &snapshot["status"];
        Ok(match status["error"]["message"].as_str() {
            _ if status["readyToUse"] == true => Snapshot::Ready,
            Some(error) => Snapshot::Failing(error.to_owned()),
            None => Snapshot::Waiting,
        })
    }

    pub async fn remove_snapshot(&self, id: &str) -> Result<()> {
        self.client.delete(Kind::Snapshot, &snapshot_name(id)).await
    }

    fn disk(&self, bay: &Wanted<'_>) -> u64 {
        bay.size.disk.unwrap_or(self.settings.disk)
    }

    /// Has the bay's volume get larger, if its storage class can do that.
    pub async fn grow(&self, bay: &Wanted<'_>) -> Result<()> {
        let change = json!({ "spec": { "resources": { "requests": { "storage": self.disk(bay).to_string() } } } });
        self.client.change(Kind::Volume, &name(bay.id), change).await
    }

    /// Makes what outlives a pod: the token and a volume.
    async fn keep(&self, name: &str, labels: &Value, token: &str, disk: u64, snapshot: Option<&str>) -> Result<()> {
        let mut claim = json!({
            "accessModes": ["ReadWriteOnce"],
            "resources": { "requests": { "storage": disk.to_string() } },
        });
        if let Some(class) = &self.settings.storage_class {
            claim["storageClassName"] = class.as_str().into();
        }
        if let Some(id) = snapshot {
            claim["dataSource"] = json!({ "apiGroup": "snapshot.storage.k8s.io", "kind": "VolumeSnapshot", "name": snapshot_name(id) });
        }
        self.client.apply(Kind::Volume, name, json!({ "metadata": { "labels": labels }, "spec": claim })).await?;
        // Last, as it tells that all is there.
        let secret = json!({ "metadata": { "labels": labels }, "type": "Opaque", "data": { "token": BASE64.encode(token) } });
        self.client.apply(Kind::Secret, name, secret).await
    }

    /// Has the bay have a pod. One that runs already stays as it is.
    pub async fn wake(&self, bay: &Wanted<'_>) -> Result<()> {
        let labels = labels(bay.id);
        let set = json!({
            "metadata": {
                "labels": labels,
                "annotations": { "hangar.dev/name": bay.name, "hangar.dev/owner": bay.owner },
            },
            "spec": {
                "replicas": 1,
                "serviceName": "",
                "selector": { "matchLabels": { BAY: bay.id } },
                // A change ends no bay that runs.
                "updateStrategy": { "type": "OnDelete" },
                "template": self.template(bay),
            },
        });
        self.client.apply(Kind::Set, &name(bay.id), set).await
    }

    /// Ends the bay's pod, which stops the bay. Its volume stays.
    pub async fn park(&self, id: &str) -> Result<()> {
        self.client.change(Kind::Set, &name(id), json!({ "spec": { "replicas": 0 } })).await
    }

    /// Ends the bay's pod, so that there is a new one.
    pub async fn renew(&self, id: &str) -> Result<()> {
        self.client.delete(Kind::Pod, &pod(id)).await
    }

    /// Deletes all that belongs to the bay.
    pub async fn remove(&self, id: &str) -> Result<()> {
        self.remove_all(&name(id)).await
    }

    async fn remove_all(&self, name: &str) -> Result<()> {
        for kind in [Kind::Set, Kind::Volume, Kind::Secret] {
            self.client.delete(kind, name).await?;
        }
        Ok(())
    }

    /// How the bay's pod is, for who waits for it.
    pub async fn state(&self, bay: &Wanted<'_>) -> Result<State> {
        let Some(pod) = self.client.get(Kind::Pod, &pod(bay.id)).await? else {
            return Ok(State::Waiting("Waiting for the bay's pod".into()));
        };
        if !pod["metadata"]["deletionTimestamp"].is_null() {
            return Ok(State::Waiting("Waiting for the bay's earlier pod to end".into()));
        }
        if pod["metadata"]["labels"][REVISION] != self.template(bay)["metadata"]["labels"][REVISION] {
            return Ok(State::Outdated);
        }
        Ok(state_of(&pod))
    }

    /// The pod of a bay.
    fn template(&self, bay: &Wanted) -> Value {
        let settings = &self.settings;
        let requested = |all: f64, part: f64| (all * part.clamp(0.0, 1.0)) as u64;
        let requests = json!({
            "memory": requested(memory(bay.bay_type, bay.size) as f64, settings.requested_memory).to_string(),
            "cpu": format!("{}m", requested(f64::from(bay.size.processors) * 1000.0, settings.requested_processors).max(1)),
        });
        let arguments = vec![
            "--common=/data".to_owned(),
            format!("--memory={}", bay.size.memory),
            format!("--processors={}", bay.size.processors),
            format!("--disk={}", self.disk(bay)),
        ];
        let purpose = Purpose { name: &name(bay.id), command: "bay", bay_type: bay.bay_type, size: bay.size };
        let spec = self.pod(&purpose, arguments, requests);
        let mut labels = labels(bay.id);
        labels[REVISION] = hash(&spec).into();
        json!({ "metadata": { "labels": labels }, "spec": spec })
    }

    /// The specification of a pod in which a host runs.
    fn pod(&self, purpose: &Purpose<'_>, arguments: Vec<String>, requests: Value) -> Value {
        let Purpose { name, command, bay_type, size } = *purpose;
        let settings = &self.settings;
        let container = |name: &str, command: Value| {
            let mut container = json!({
                "name": name,
                "image": settings.image,
                "command": command,
                // Says in the pod's state why it failed.
                "terminationMessagePolicy": "FallbackToLogsOnError",
                "securityContext": {
                    "allowPrivilegeEscalation": false,
                    "readOnlyRootFilesystem": true,
                    "capabilities": { "drop": ["ALL"] },
                },
            });
            if let Some(policy) = &settings.image_pull_policy {
                container["imagePullPolicy"] = policy.as_str().into();
            }
            container
        };
        let mut line = vec![
            PROGRAM.to_owned(),
            command.to_owned(),
            "--folder=/data".to_owned(),
            format!("--server={}", settings.server),
            "--token=/token/token".to_owned(),
            format!("--certificate={}", self.identity.certificate),
        ];
        line.extend(arguments);
        if bay_type == BayType::Container {
            line.push("--container".to_owned());
        }
        let mut host = container(command, json!(line));
        // The host sees to it that the bay uses no more processors than it has.
        host["resources"] = json!({ "requests": requests, "limits": { "memory": memory(bay_type, size).to_string() } });
        match bay_type {
            BayType::Vm => host["resources"]["limits"][&settings.device] = "1".into(),
            // All of this is only within the pod's user namespace. The host checks that there is one.
            BayType::Container => {
                host["securityContext"] = json!({
                    "runAsUser": 0,
                    "runAsGroup": 0,
                    "runAsNonRoot": false,
                    "readOnlyRootFilesystem": true,
                    "capabilities": { "add": ["ALL"] },
                    "procMount": "Unmasked",
                    "seccompProfile": { "type": "Unconfined" },
                    "appArmorProfile": { "type": "Unconfined" },
                });
            }
        }
        host["volumeMounts"] = json!([
            { "name": "data", "mountPath": "/data" },
            { "name": "token", "mountPath": "/token", "readOnly": true },
            { "name": "temporary", "mountPath": "/tmp" },
        ]);
        let mut spec = json!({
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "terminationGracePeriodSeconds": TIME_TO_STOP.as_secs(),
            "securityContext": {
                "runAsNonRoot": true,
                "runAsUser": USER,
                "runAsGroup": USER,
                "fsGroup": USER,
                "fsGroupChangePolicy": "OnRootMismatch",
                "supplementalGroups": settings.groups,
                "seccompProfile": { "type": "RuntimeDefault" },
            },
            "containers": [host],
            "volumes": [
                { "name": "data", "persistentVolumeClaim": { "claimName": name } },
                { "name": "token", "secret": { "secretName": name } },
                { "name": "temporary", "emptyDir": {} },
            ],
        });
        if bay_type == BayType::Container {
            spec["hostUsers"] = false.into();
            // The volume's files belong to all of the bay's users.
            let security = spec["securityContext"].as_object_mut().unwrap();
            security.retain(|key, _| !key.starts_with("fsGroup") && key != "supplementalGroups");
            if let Some(class) = &settings.container_class {
                spec["runtimeClassName"] = class.as_str().into();
            }
        }
        if settings.check_network {
            spec["initContainers"] = json!([container("network", json!([PROGRAM, "probe-pod"]))]);
        }
        for (key, value) in &settings.pod {
            spec[key] = value.clone();
        }
        spec
    }
}

/// All that belongs to the host that prepares templates.
fn templates(bay_type: BayType) -> &'static str {
    match bay_type {
        BayType::Vm => "hangar-templates",
        BayType::Container => "hangar-templates-container",
    }
}

/// How much memory a pod needs at most for a bay of this size.
fn memory(bay_type: BayType, size: Size) -> u64 {
    match bay_type {
        BayType::Vm => most_memory(size),
        BayType::Container => size.memory + FOR_HOST,
    }
}

fn labels(id: &str) -> Value {
    json!({ "app.kubernetes.io/name": "hangar-bay", "app.kubernetes.io/managed-by": "hangar", BAY: id })
}

fn name(id: &str) -> String {
    format!("hangar-bay-{id}")
}

fn snapshot_name(id: &str) -> String {
    format!("hangar-backup-{id}")
}

fn pod(id: &str) -> String {
    format!("{}-0", name(id))
}

fn hash(value: &Value) -> String {
    Sha256::digest(value.to_string()).iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

fn state_of(pod: &Value) -> State {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let status = &pod["status"];
    let scheduled = list(&status["conditions"]).into_iter().find(|condition| condition["type"] == "PodScheduled");
    if let Some(condition) = scheduled.filter(|condition| condition["status"] == "False") {
        let reason = condition["message"].as_str().unwrap_or("Kubernetes gives no reason").trim_end_matches('.').to_owned();
        return State::Waiting(format!("Waiting for a node that has room for the bay: {reason}"));
    }
    for container in list(&status["initContainerStatuses"]).iter().chain(&list(&status["containerStatuses"])) {
        for ended in [&container["state"]["terminated"], &container["lastState"]["terminated"]] {
            let is_failed = ended["exitCode"].as_i64().is_some_and(|code| code != 0);
            if is_failed && container["state"]["running"].is_null() {
                let message = ended["message"].as_str().or(ended["reason"].as_str()).unwrap_or("It gives no reason").trim();
                return State::Failed(format!("The bay's pod failed. {message}"));
            }
        }
        let waiting = &container["state"]["waiting"];
        match waiting["reason"].as_str() {
            None | Some("ContainerCreating" | "PodInitializing") => {}
            Some(reason) => {
                let message = waiting["message"].as_str().unwrap_or_default();
                return State::Failing(format!("The bay's pod can't start. {reason}: {message}"));
            }
        }
    }
    if list(&status["containerStatuses"]).first().is_some_and(|container| !container["state"]["running"].is_null()) {
        return State::Running;
    }
    State::Waiting("Starting the bay's pod".into())
}

/// Reads an amount as Kubernetes writes it, such as `50Gi`.
fn bytes<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse(&text).map_err(serde::de::Error::custom)
}

fn parse(text: &str) -> Result<u64> {
    let digits = text.trim_end_matches(|letter: char| letter.is_ascii_alphabetic());
    let unit = match &text[digits.len()..] {
        "" => 1,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        "Ti" => 1 << 40,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "T" => 1_000_000_000_000,
        _ => bail!("{text} is no amount. Write it as in 50Gi"),
    };
    let number: u64 = digits.parse().with_context(|| format!("{text} is no amount. Write it as in 50Gi"))?;
    number.checked_mul(unit).with_context(|| format!("{text} is too much"))
}
