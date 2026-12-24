//! Takes connections, encrypted if the server has a certificate.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail};
use axum::serve::{IncomingStream, Listener};
use rcgen::{CertificateParams, KeyPair};
use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{Receiver, channel};
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

const TIME_TO_GREET: Duration = Duration::from_secs(10);

/// How long a certificate is used before it is looked at whether there is a new one.
const TIME_TO_RENEW: Duration = Duration::from_secs(60 * 60);

/// What the server proves with that it is the one that a client wants.
#[derive(Clone)]
pub enum Certificate {
    /// Files in the PEM format, of an administrator.
    Files {
        /// The certificate, followed by those that vouch for it.
        chain: PathBuf,
        key: PathBuf,
    },
    Own(Identity),
}

/// A certificate that nobody vouches for, and its key, as PEM. Who is to trust the server is told the certificate.
#[derive(Clone)]
pub struct Identity {
    pub certificate: String,
    pub key: String,
}

impl Identity {
    /// For a server that is reached by this name.
    pub fn new(host: &str) -> Result<Self> {
        let key = KeyPair::generate()?;
        let mut parameters = CertificateParams::new(vec![host.to_owned()])?;
        // Those who trust it would have to be told of another one.
        parameters.not_after = rcgen::date_time_ymd(2100, 1, 1);
        Ok(Self { certificate: parameters.self_signed(&key)?.pem(), key: key.serialize_pem() })
    }
}

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// Connections that are ready to be used.
pub struct Ready {
    connections: Receiver<(Box<dyn Stream>, SocketAddr)>,
    address: SocketAddr,
}

impl Ready {
    pub async fn listen(address: SocketAddr, certificate: Option<Certificate>) -> Result<Self> {
        let listener = TcpListener::bind(address).await.with_context(|| format!("Couldn't listen on {address}"))?;
        let address = listener.local_addr()?;
        let mut encryption = match certificate {
            Some(certificate) => Some((certificate.load()?, SystemTime::now(), certificate)),
            None => None,
        };
        let (sender, connections) = channel(64);
        tokio::spawn(async move {
            loop {
                let (stream, from) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        log::warn!("Couldn't take a connection: {error}");
                        // As when too many files are open.
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                if let Some((acceptor, loaded, certificate)) = &mut encryption
                    && loaded.elapsed().is_ok_and(|elapsed| elapsed > TIME_TO_RENEW)
                {
                    match certificate.load() {
                        Ok(new) => *acceptor = new,
                        Err(error) => log::error!("The server goes on with the certificate that it has: {error:#}"),
                    }
                    *loaded = SystemTime::now();
                }
                let acceptor = encryption.as_ref().map(|(acceptor, ..)| acceptor.clone());
                let sender = sender.clone();
                // Nobody holds up the others.
                tokio::spawn(async move {
                    if let Ok(stream) = greet(stream, acceptor).await {
                        let _ = sender.send((stream, from)).await;
                    }
                });
            }
        });
        Ok(Self { connections, address })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

async fn greet(stream: TcpStream, acceptor: Option<TlsAcceptor>) -> Result<Box<dyn Stream>> {
    stream.set_nodelay(true)?;
    // Has the system notice when the other end is gone without a word, as when a laptop sleeps.
    let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    SockRef::from(&stream).set_tcp_keepalive(&keepalive)?;
    Ok(match acceptor {
        Some(acceptor) => Box::new(timeout(TIME_TO_GREET, acceptor.accept(stream)).await??),
        None => Box::new(stream),
    })
}

impl Certificate {
    fn load(&self) -> Result<TlsAcceptor> {
        let read = |path: &PathBuf| fs::read(path).with_context(|| format!("Couldn't read {}", path.display()));
        let (chain, key) = match self {
            Self::Files { chain, key } => (read(chain)?, read(key)?),
            Self::Own(Identity { certificate, key }) => (certificate.clone().into_bytes(), key.clone().into_bytes()),
        };
        let chain: Vec<_> = CertificateDer::pem_slice_iter(&chain).collect::<Result<_, _>>().context("Couldn't read the certificate")?;
        if chain.is_empty() {
            bail!("The certificate's file has none");
        }
        let key = PrivateKeyDer::from_pem_slice(&key).context("Couldn't read the certificate's key")?;
        let mut config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .context("The certificate can't be used with this key")?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

impl Listener for Ready {
    type Io = Pin<Box<dyn Stream>>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.connections.recv().await {
            Some((stream, from)) => (Pin::new(stream), from),
            // The task that sends them never ends by itself.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        Ok(self.address)
    }
}

/// The address of a client, for handlers.
#[derive(Clone)]
pub struct Client(pub SocketAddr);

impl axum::extract::connect_info::Connected<IncomingStream<'_, Ready>> for Client {
    fn connect_info(stream: IncomingStream<'_, Ready>) -> Self {
        Self(*stream.remote_addr())
    }
}
