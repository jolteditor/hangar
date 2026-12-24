//! The API of the Kubernetes cluster that the server runs in, as far as it is needed.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use tokio::task::spawn_blocking;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use ureq::Agent;
use ureq::http::Request;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

/// What Kubernetes gives a pod whose service account may use the API.
const ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

/// Who has set what an object has, for others who change it.
const MANAGER: &str = "hangar";

const TIME_TO_ANSWER: Duration = Duration::from_secs(30);

/// The kinds of objects that bays consist of.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Pod,
    Secret,
    Volume,
    /// Of a volume. It is no part of Kubernetes itself, so not every cluster has them.
    Snapshot,
    Set,
}

impl Kind {
    fn path(self) -> (&'static str, &'static str) {
        match self {
            Self::Pod => ("api/v1", "pods"),
            Self::Secret => ("api/v1", "secrets"),
            Self::Volume => ("api/v1", "persistentvolumeclaims"),
            Self::Snapshot => ("apis/snapshot.storage.k8s.io/v1", "volumesnapshots"),
            Self::Set => ("apis/apps/v1", "statefulsets"),
        }
    }

    /// What an object has to say about itself.
    fn head(self) -> (&'static str, &'static str) {
        match self {
            Self::Pod => ("v1", "Pod"),
            Self::Secret => ("v1", "Secret"),
            Self::Volume => ("v1", "PersistentVolumeClaim"),
            Self::Snapshot => ("snapshot.storage.k8s.io/v1", "VolumeSnapshot"),
            Self::Set => ("apps/v1", "StatefulSet"),
        }
    }
}

/// Uses the API in the server's own namespace.
#[derive(Clone)]
pub struct Client {
    agent: Agent,
    address: String,
    namespace: String,
}

impl Client {
    pub fn new() -> Result<Self> {
        let set = |name: &str| std::env::var(name).with_context(|| format!("The server doesn't run in Kubernetes: {name} isn't set"));
        let (host, port) = (set("KUBERNETES_SERVICE_HOST")?, set("KUBERNETES_SERVICE_PORT")?);
        let host = if host.contains(':') { format!("[{host}]") } else { host };
        let certificate = Certificate::from_pem(&read("ca.crt")?)?;
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(TIME_TO_ANSWER))
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::Specific(Arc::new(vec![certificate])))
                    .unversioned_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()))
                    .build(),
            )
            .build()
            .new_agent();
        let namespace = String::from_utf8(read("namespace")?)?.trim().to_owned();
        Ok(Self { agent, address: format!("https://{host}:{port}"), namespace })
    }

    /// Has the object be as described, whether there is one already or not.
    pub async fn apply(&self, kind: Kind, name: &str, mut object: Value) -> Result<()> {
        let (version, title) = kind.head();
        object["apiVersion"] = version.into();
        object["kind"] = title.into();
        object["metadata"]["name"] = name.into();
        let query = format!("?fieldManager={MANAGER}&force=true");
        self.ask("PATCH", kind, name, &query, "application/apply-patch+yaml", Some(object)).await.map(drop)
    }

    pub async fn get(&self, kind: Kind, name: &str) -> Result<Option<Value>> {
        self.ask("GET", kind, name, "", "", None).await
    }

    /// Changes only what is given.
    pub async fn change(&self, kind: Kind, name: &str, change: Value) -> Result<()> {
        self.ask("PATCH", kind, name, "", "application/merge-patch+json", Some(change)).await.map(drop)
    }

    /// Done too if there is no such object.
    pub async fn delete(&self, kind: Kind, name: &str) -> Result<()> {
        self.ask("DELETE", kind, name, "", "", None).await.map(drop)
    }

    /// None if there is no such object.
    async fn ask(
        &self,
        method: &'static str,
        kind: Kind,
        name: &str,
        query: &str,
        content: &'static str,
        body: Option<Value>,
    ) -> Result<Option<Value>> {
        let (group, plural) = kind.path();
        let address = format!("{}/{group}/namespaces/{}/{plural}/{name}{query}", self.address, self.namespace);
        let (agent, name) = (self.agent.clone(), name.to_owned());
        spawn_blocking(move || {
            // It changes now and then.
            let token = String::from_utf8(read("token")?)?;
            let request = Request::builder().method(method).uri(address).header("Authorization", format!("Bearer {}", token.trim()));
            let answer = match body {
                Some(body) => agent.run(request.header("Content-Type", content).body(serde_json::to_vec(&body)?)?),
                None => agent.run(request.body(())?),
            };
            let mut answer = answer.context("Couldn't reach the API of Kubernetes")?;
            let status = answer.status().as_u16();
            let body = answer.body_mut().read_to_vec()?;
            match status {
                200..300 => Ok(Some(serde_json::from_slice(&body)?)),
                404 if method != "PATCH" => Ok(None),
                _ => {
                    let failure: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let message = failure["message"].as_str().unwrap_or("no reason given");
                    bail!("Kubernetes refused to {method} the {kind:?} {name} ({status}): {message}")
                }
            }
        })
        .await?
    }
}

fn read(name: &str) -> Result<Vec<u8>> {
    let path = Path::new(ACCOUNT).join(name);
    fs::read(&path).with_context(|| format!("Couldn't read {}", path.display()))
}
