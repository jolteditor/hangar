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
use hangar_types::Size;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::kubernetes::{Client, Kind};
use crate::listen::{Certificate, Identity};

/// The user in the pod. Its files belong to it.
const USER: u32 = 1000;

/// On a bay's pod, which describes the pod that was wanted when it was made.
const REVISION: &str = "hangar.dev/revision";

/// On all that belongs to a bay, with its ID.
const BAY: &str = "hangar.dev/bay";

/// Where Hangar is in its image.
const PROGRAM: &str = "/opt/hangar/hangar-host";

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
    /// The resource by which nodes hand out `/dev/kvm`.
    device: String,
    #[serde(default)]
    storage_class: Option<String>,
    /// How large each bay's volume is.
    #[serde(deserialize_with = "bytes")]
    disk: u64,
    #[serde(deserialize_with = "bytes")]
    pub most_memory: u64,
    pub most_processors: u8,
    /// What part of a bay's memory and processors is kept free for it.
    requested_memory: f64,
    requested_processors: f64,
    /// Whether a pod checks that it can't reach the cluster, before its bay starts.
    check_network: bool,
    /// What else pods are to have, such as `nodeSelector`.
    #[serde(default)]
    pod: Map<String, Value>,
    /// For the groups that own `/dev/kvm` on nodes.
    #[serde(default)]
    groups: Vec<u32>,
}

/// A bay as it is to be.
pub struct Wanted<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub owner: &'a str,
    pub size: Size,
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

    /// Makes all that a new bay needs.
    pub async fn add(&self, bay: &Wanted<'_>, token: &str) -> Result<()> {
        let labels = labels(bay.id);
        let secret = json!({ "metadata": { "labels": labels }, "type": "Opaque", "data": { "token": BASE64.encode(token) } });
        self.client.apply(Kind::Secret, &name(bay.id), secret).await?;
        let mut claim = json!({
            "accessModes": ["ReadWriteOnce"],
            "resources": { "requests": { "storage": self.settings.disk.to_string() } },
        });
        if let Some(class) = &self.settings.storage_class {
            claim["storageClassName"] = class.as_str().into();
        }
        self.client.apply(Kind::Volume, &name(bay.id), json!({ "metadata": { "labels": labels }, "spec": claim })).await?;
        self.wake(bay).await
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
        for kind in [Kind::Set, Kind::Volume, Kind::Secret] {
            self.client.delete(kind, &name(id)).await?;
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

    fn template(&self, bay: &Wanted) -> Value {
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
        let mut host = container(
            "bay",
            json!([
                PROGRAM,
                "bay",
                "--folder=/data",
                "--common=/data",
                format!("--server={}", settings.server),
                "--token=/token/token",
                format!("--certificate={}", self.identity.certificate),
                format!("--memory={}", bay.size.memory),
                format!("--processors={}", bay.size.processors),
            ]),
        );
        let most = most_memory(bay.size);
        let requested = |all: f64, part: f64| (all * part.clamp(0.0, 1.0)) as u64;
        host["resources"] = json!({
            "requests": {
                "memory": requested(most as f64, settings.requested_memory).to_string(),
                "cpu": format!("{}m", requested(f64::from(bay.size.processors) * 1000.0, settings.requested_processors).max(1)),
            },
            // A VM uses no more processors than it has, so they need no limit.
            "limits": { "memory": most.to_string(), settings.device.as_str(): "1" },
        });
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
                { "name": "data", "persistentVolumeClaim": { "claimName": name(bay.id) } },
                { "name": "token", "secret": { "secretName": name(bay.id) } },
                { "name": "temporary", "emptyDir": {} },
            ],
        });
        if settings.check_network {
            spec["initContainers"] = json!([container("network", json!([PROGRAM, "probe-pod"]))]);
        }
        for (key, value) in &settings.pod {
            spec[key] = value.clone();
        }
        let mut labels = labels(bay.id);
        labels[REVISION] = hash(&spec).into();
        json!({ "metadata": { "labels": labels }, "spec": spec })
    }
}

fn labels(id: &str) -> Value {
    json!({ "app.kubernetes.io/name": "hangar-bay", "app.kubernetes.io/managed-by": "hangar", BAY: id })
}

fn name(id: &str) -> String {
    format!("hangar-bay-{id}")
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
