//! Downloads images from their registries, as a VM bay needs no Docker here.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use rustls::crypto::aws_lc_rs;
use ruzstd::decoding::StreamingDecoder;
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::http::Response;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Body};

/// The kinds of manifest that are understood.
const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, \
                         application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

/// The most bytes of a manifest.
const MAX_MANIFEST: u64 = 8 << 20;

pub fn client() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        // Registries send downloads on to other servers.
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .user_agent("hangar")
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::PlatformVerifier)
                .unversioned_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()))
                .build(),
        )
        .build()
        .new_agent()
}

/// The name and the password of someone who may download from a registry.
pub type Login<'a> = (&'a str, &'a str);

/// An image in its registry.
pub struct Image {
    client: Agent,
    /// Where the registry has it.
    address: String,
    repository: String,
    /// Whether the registry is on this computer, and so needs no encryption.
    is_local: bool,
    /// The login, as HTTP has it.
    login: Option<String>,
    /// What the registry wants with each request, once it has said so.
    authorization: Option<String>,
    config: Blob,
    layers: Vec<Blob>,
    /// The hash of its manifest, which names just this version of it.
    pub digest: String,
}

#[derive(Deserialize)]
struct Blob {
    digest: String,
}

#[derive(Deserialize)]
struct Manifest {
    config: Blob,
    layers: Vec<Blob>,
}

#[derive(Deserialize)]
struct Index {
    manifests: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    digest: String,
    platform: Option<Platform>,
}

#[derive(Deserialize)]
struct Platform {
    os: String,
    architecture: String,
}

impl Image {
    /// Looks up an image, named as for Docker, for an architecture as Rust names it.
    pub fn find(name: &str, architecture: &str, login: Option<Login>) -> Result<Self> {
        let (registry, repository, version) = parse(name)?;
        let host = if registry == "docker.io" { "registry-1.docker.io" } else { registry.as_str() };
        let is_local = matches!(host.split(':').next(), Some("localhost" | "127.0.0.1"));
        let scheme = if is_local { "http" } else { "https" };
        let mut image = Self {
            client: client(),
            address: format!("{scheme}://{host}/v2/{repository}"),
            repository,
            is_local,
            login: login.map(|(name, password)| format!("Basic {}", BASE64_STANDARD.encode(format!("{name}:{password}")))),
            authorization: None,
            config: Blob { digest: String::new() },
            layers: vec![],
            digest: String::new(),
        };
        let mut manifest = image.manifest(&version).with_context(|| format!("Couldn't find the image {name}"))?;
        if let Ok(index) = serde_json::from_slice::<Index>(&manifest) {
            let architecture = match architecture {
                "aarch64" => "arm64",
                "x86_64" => "amd64",
                other => other,
            };
            let fits = |platform: &Platform| platform.os == "linux" && platform.architecture == architecture;
            let entry = index.manifests.iter().find(|entry| entry.platform.as_ref().is_some_and(fits));
            let entry = entry.with_context(|| format!("The image {name} isn't made for {architecture}"))?;
            manifest = image.manifest(&entry.digest)?;
        }
        image.digest = digest(&manifest);
        let manifest: Manifest = serde_json::from_slice(&manifest).with_context(|| format!("The manifest of {name} can't be read"))?;
        (image.config, image.layers) = (manifest.config, manifest.layers);
        Ok(image)
    }

    /// Its environment variables, as in `NAME=value`.
    pub fn variables(&mut self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Config {
            config: Option<Inner>,
        }
        #[derive(Deserialize)]
        struct Inner {
            #[serde(rename = "Env")]
            variables: Option<Vec<String>>,
        }
        let mut text = vec![];
        let blob = self.config.digest.clone();
        self.download(&blob, &mut |reader| Ok(reader.take(MAX_MANIFEST).read_to_end(&mut text).map(drop)?))?;
        let config: Config = serde_json::from_slice(&text).context("The image's configuration can't be read")?;
        Ok(config.config.and_then(|config| config.variables).unwrap_or_default())
    }

    /// Writes its layers one after the other, as plain tar archives. Returns their sizes.
    pub fn write_layers(&mut self, file: &mut File) -> Result<Vec<u64>> {
        let blobs: Vec<_> = self.layers.iter().map(|blob| blob.digest.clone()).collect();
        let mut sizes = vec![];
        for blob in blobs {
            let mut size = 0;
            self.download(&blob, &mut |reader| {
                size = unpack(reader, file)?;
                Ok(())
            })?;
            sizes.push(size);
        }
        file.flush()?;
        Ok(sizes)
    }

    fn manifest(&mut self, version: &str) -> Result<Vec<u8>> {
        let response = self.get(&format!("/manifests/{version}"))?;
        let mut text = vec![];
        response.into_body().into_reader().take(MAX_MANIFEST).read_to_end(&mut text)?;
        if version.starts_with("sha256:") && digest(&text) != version {
            bail!("The registry sent another manifest than {version}");
        }
        Ok(text)
    }

    /// Gives a file to `read`, and then checks that it was the right one.
    fn download(&mut self, blob: &str, read: &mut dyn FnMut(&mut dyn BufRead) -> Result<()>) -> Result<()> {
        let response = self.get(&format!("/blobs/{blob}"))?;
        let body = response.into_body().into_with_config().limit(u64::MAX).reader();
        let mut reader = BufReader::with_capacity(1 << 20, Hashed { inner: body, hash: Sha256::new() });
        read(&mut reader).context("The image can't be read")?;
        // An archive's reader may stop before the end.
        std::io::copy(&mut reader, &mut std::io::sink())?;
        let found = format!("sha256:{}", hex(&reader.into_inner().hash.finalize()));
        if found != blob {
            bail!("The registry sent another file than {blob}");
        }
        Ok(())
    }

    fn get(&mut self, path: &str) -> Result<Response<Body>> {
        let mut response = self.ask(path)?;
        // Also when a token has expired, as they do after some minutes.
        if response.status() == 401 {
            let challenge = response.headers().get("www-authenticate").and_then(|value| value.to_str().ok()).unwrap_or_default();
            self.authorization = Some(self.sign_in(challenge)?);
            response = self.ask(path)?;
        }
        match response.status().as_u16() {
            200 => Ok(response),
            401 | 403 | 404 => bail!(self.missing()),
            429 => bail!("The registry allows no more downloads for now"),
            status => bail!("The registry answered with the status {status}"),
        }
    }

    fn ask(&self, path: &str) -> Result<Response<Body>> {
        let address = format!("{}{path}", self.address);
        let mut request = self.client.get(&address).header("Accept", MANIFESTS);
        if let Some(authorization) = &self.authorization {
            request = request.header("Authorization", authorization);
        }
        request.call().with_context(|| format!("Couldn't reach {address}"))
    }

    fn missing(&self) -> &'static str {
        if self.login.is_some() {
            "The registry has no such image, or none that this login may download"
        } else {
            "The registry has no such public image"
        }
    }

    /// Gets a token from where the registry says, for anyone if there is no login.
    fn sign_in(&self, challenge: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Answer {
            token: Option<String>,
            /// Some registries call it this, or send both.
            access_token: Option<String>,
        }
        let Some(parameters) = challenge.strip_prefix("Bearer ") else {
            return self.login.clone().ok_or_else(|| anyhow!("The registry needs a login"));
        };
        let parameter = |name: &str| {
            parameters.split(',').find_map(|part| part.trim().strip_prefix(name)?.strip_prefix("=\"")?.strip_suffix('"').map(str::to_owned))
        };
        let realm = parameter("realm").context("The registry doesn't say how to sign in")?;
        let mut request = self.client.get(&realm);
        if let Some(login) = &self.login {
            if !self.is_local && !realm.starts_with("https://") {
                bail!("The registry wants the login without encryption");
            }
            request = request.header("Authorization", login);
        }
        if let Some(service) = parameter("service") {
            request = request.query("service", service);
        }
        let answer = request.query("scope", format!("repository:{}:pull", self.repository)).call()?;
        if answer.status() != 200 {
            bail!(self.missing());
        }
        let answer: Answer = serde_json::from_reader(answer.into_body().into_reader()).context("The registry's token can't be read")?;
        Ok(format!("Bearer {}", answer.token.or(answer.access_token).context("The registry sent no token")?))
    }
}

/// The registry, repository and version of an image's name, as Docker reads it.
fn parse(name: &str) -> Result<(String, String, String)> {
    let (rest, digest) = match name.split_once('@') {
        Some((rest, digest)) => (rest, Some(digest)),
        None => (name, None),
    };
    // A colon before the last slash is that of a port.
    let (path, tag) = match rest.rsplit_once(':') {
        Some((path, tag)) if !tag.contains('/') => (path, tag),
        _ => (rest, "latest"),
    };
    let (registry, repository) = match path.split_once('/') {
        Some((first, repository)) if first.contains(['.', ':']) || first == "localhost" => (first, repository.to_owned()),
        Some(_) => ("docker.io", path.to_owned()),
        None => ("docker.io", format!("library/{path}")),
    };
    let version = digest.unwrap_or(tag);
    let is_plain = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-/:".contains(&byte));
    if ![registry, &repository, version].into_iter().all(is_plain) || repository.bytes().any(|byte| byte.is_ascii_uppercase()) {
        bail!("{name} isn't a template of Hangar's or the name of an image");
    }
    Ok((registry.to_owned(), repository, version.to_owned()))
}

/// Unpacks a file that is packed by gzip or zstd, which its first bytes tell. Returns its size then.
fn unpack(reader: &mut dyn BufRead, file: &mut File) -> Result<u64> {
    let start = reader.fill_buf()?;
    if start.starts_with(&[0x1f, 0x8b]) {
        return Ok(std::io::copy(&mut flate2::bufread::MultiGzDecoder::new(reader), file)?);
    }
    if !start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Ok(std::io::copy(reader, file)?);
    }
    let mut size = 0;
    // It may be in several parts, some of which are notes to be skipped.
    while !reader.fill_buf()?.is_empty() {
        match StreamingDecoder::new(&mut *reader) {
            Ok(mut part) => size += std::io::copy(&mut part, file)?,
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame { length, .. })) => {
                std::io::copy(&mut (&mut *reader).take(length.into()), &mut std::io::sink())?;
            }
            Err(error) => bail!("{error}"),
        }
    }
    Ok(size)
}

struct Hashed<R> {
    inner: R,
    hash: Sha256,
}

impl<R: Read> Read for Hashed<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.hash.update(&buffer[..count]);
        Ok(count)
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
