use std::fmt;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use hangar_types::api::{Event, Failure, PATH};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ClientConfig, RootCertStore};
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, Uri, header};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};
use ureq::http;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

const TIME_TO_CONNECT: Duration = Duration::from_secs(15);

/// What carries a connection to a server.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

pub type Socket = WebSocketStream<MaybeTlsStream<Box<dyn Stream>>>;

/// A server, as someone with or without a token.
#[derive(Clone, Debug)]
pub struct Server {
    /// Without a path, and without a slash at the end.
    address: String,
    token: Option<String>,
    /// A socket that leads to the server, for who can't dial it.
    through: Option<PathBuf>,
    /// The only certificate that the server may have, as PEM. If none is given, it is one that the system trusts.
    certificate: Option<String>,
}

/// The server understood a request, and refused it.
#[derive(Debug)]
pub struct Refused {
    /// Of HTTP.
    pub status: u16,
    pub error: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error)
    }
}

impl std::error::Error for Refused {}

impl Server {
    /// The server at this address, such as `https://hangar.example.com`. The start may be left out.
    pub fn new(address: &str, token: Option<String>) -> Result<Self> {
        let address = address.trim_end_matches('/');
        let address = if address.contains("://") { address.to_owned() } else { format!("https://{address}") };
        let parsed: Uri = address.parse().with_context(|| format!("{address} is no address of a server"))?;
        if !matches!(parsed.scheme_str(), Some("http" | "https")) || parsed.host().is_none() || !matches!(parsed.path(), "" | "/") {
            bail!("{address} is no address of a server. Write it as in https://hangar.example.com");
        }
        Ok(Self { address, token, through: None, certificate: None })
    }

    /// Has all connections go through this socket.
    pub fn through(self, socket: Option<PathBuf>) -> Self {
        Self { through: socket, ..self }
    }

    /// Trusts only this certificate, as PEM.
    pub fn trusting(self, certificate: Option<String>) -> Self {
        Self { certificate, ..self }
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn host(&self) -> String {
        // It was looked at when this was made.
        self.uri().host().unwrap_or_default().trim_matches(['[', ']']).to_owned()
    }

    pub fn port(&self) -> u16 {
        self.uri().port_u16().unwrap_or(if self.is_encrypted() { 443 } else { 80 })
    }

    /// Refuses a server to which passwords and tokens would go for others to read.
    pub fn check_encrypted(&self) -> Result<()> {
        let is_here = matches!(self.host().as_str(), "localhost" | "127.0.0.1" | "::1");
        if !self.is_encrypted() && !is_here {
            bail!("The connection to {} isn't encrypted. If the network is, add --insecure", self.address);
        }
        Ok(())
    }

    pub fn is_encrypted(&self) -> bool {
        self.address.starts_with("https:")
    }

    fn uri(&self) -> Uri {
        self.address.parse().unwrap_or_default()
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.ask("GET", path, &())
    }

    /// Sends a request, and reads the answer.
    pub fn ask<T: DeserializeOwned>(&self, method: &str, path: &str, body: &impl Serialize) -> Result<T> {
        let answer = self.send(method, path, body)?.into_body().read_to_vec().context("The server's answer broke off")?;
        serde_json::from_slice(&answer).context("The server gave an answer that this version of Hangar doesn't know")
    }

    /// Sends a request that is answered with events, and waits until it is done.
    pub fn follow(&self, path: &str, body: &impl Serialize, progress: &mut dyn FnMut(&str)) -> Result<()> {
        let answer = BufReader::new(self.send("POST", path, body)?.into_body().into_reader());
        for line in answer.lines() {
            let line = line.context("The connection to the server was lost")?;
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str(&line)? {
                Event::Progress(text) => progress(&text),
                Event::Done => return Ok(()),
                Event::Failed(error) => bail!(error),
            }
        }
        bail!("The connection to the server was lost")
    }

    fn send(&self, method: &str, path: &str, body: &impl Serialize) -> Result<http::Response<ureq::Body>> {
        let mut request = http::Request::builder().method(method).uri(format!("{}{PATH}{path}", self.address));
        if let Some(token) = &self.token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let trusted = match &self.certificate {
            Some(certificate) => RootCerts::Specific(Arc::new(vec![Certificate::from_pem(certificate.as_bytes())?])),
            None => RootCerts::PlatformVerifier,
        };
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .timeout_connect(Some(TIME_TO_CONNECT))
            .tls_config(
                TlsConfig::builder()
                    .root_certs(trusted)
                    .unversioned_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()))
                    .build(),
            )
            .build()
            .new_agent();
        let unreachable = || format!("Couldn't reach the server {}", self.address);
        let answer = if method == "GET" {
            agent.run(request.body(())?).with_context(unreachable)?
        } else {
            let request = request.header("Content-Type", "application/json").body(serde_json::to_vec(body)?)?;
            agent.run(request).with_context(unreachable)?
        };
        let status = answer.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(answer);
        }
        Err(refused(status, &answer.into_body().read_to_vec().unwrap_or_default()).into())
    }

    fn tls(&self) -> Result<Arc<ClientConfig>> {
        static SYSTEM: OnceLock<Arc<ClientConfig>> = OnceLock::new();
        let builder = || ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions();
        if let Some(certificate) = &self.certificate {
            let mut trusted = RootCertStore::empty();
            trusted.add(CertificateDer::from_pem_slice(certificate.as_bytes()).context("Couldn't read the server's certificate")?)?;
            return Ok(Arc::new(builder()?.with_root_certificates(trusted).with_no_client_auth()));
        }
        if let Some(config) = SYSTEM.get() {
            return Ok(config.clone());
        }
        // It takes a while on some systems.
        let config = builder()?.with_platform_verifier()?.with_no_client_auth();
        Ok(SYSTEM.get_or_init(|| Arc::new(config)).clone())
    }

    /// Opens a connection.
    pub async fn open(&self, path: &str) -> Result<Socket> {
        let unreachable = || format!("Couldn't reach the server {}", self.address);
        let address = self.address.replacen("http", "ws", 1);
        let mut request = format!("{address}{PATH}{path}").into_client_request()?;
        if let Some(token) = &self.token {
            request.headers_mut().insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}"))?);
        }
        let connecting = async {
            let stream: Box<dyn Stream> = match &self.through {
                Some(socket) => Box::new(UnixStream::connect(socket).await?),
                None => {
                    let stream = TcpStream::connect((self.host(), self.port())).await?;
                    stream.set_nodelay(true)?;
                    keep_alive(&stream)?;
                    Box::new(stream)
                }
            };
            let connector = if self.is_encrypted() { Connector::Rustls(self.tls()?) } else { Connector::Plain };
            anyhow::Ok(client_async_tls_with_config(request, stream, None, Some(connector)).await)
        };
        match timeout(TIME_TO_CONNECT, connecting).await.with_context(unreachable)?.with_context(unreachable)? {
            Ok((socket, _)) => Ok(socket),
            Err(Error::Http(answer)) => Err(refused(answer.status().as_u16(), answer.body().as_deref().unwrap_or_default()).into()),
            Err(error) => Err(anyhow!(error)).with_context(unreachable),
        }
    }
}

fn refused(status: u16, body: &[u8]) -> Refused {
    let error = match serde_json::from_slice::<Failure>(body) {
        Ok(failure) => failure.error,
        Err(_) => format!("The server answered with the status {status}"),
    };
    Refused { status, error }
}

/// Has the system notice when the other end is gone without a word, as when a laptop sleeps.
fn keep_alive(stream: &TcpStream) -> Result<()> {
    let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    Ok(SockRef::from(stream).set_tcp_keepalive(&keepalive)?)
}

/// Sends something as text.
pub async fn write(socket: &mut Socket, message: &impl Serialize) -> Result<()> {
    Ok(socket.send(Message::text(serde_json::to_string(message)?)).await?)
}

/// The next text. None when the connection ends.
pub async fn read<T: DeserializeOwned>(socket: &mut Socket) -> Result<Option<T>> {
    while let Some(message) = socket.next().await {
        match message? {
            Message::Text(text) => return Ok(Some(serde_json::from_str(&text)?)),
            Message::Close(_) => break,
            _ => {}
        }
    }
    Ok(None)
}
