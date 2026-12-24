//! Takes connections, encrypted if the server has a certificate.

use std::fs::File;
use std::io::BufReader;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail};
use axum::serve::{IncomingStream, Listener};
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

/// Files in the PEM format.
#[derive(Clone)]
pub struct Certificate {
    /// The certificate, followed by those that vouch for it.
    pub chain: PathBuf,
    pub key: PathBuf,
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
        let open = |path: &PathBuf| File::open(path).map(BufReader::new).with_context(|| format!("Couldn't open {}", path.display()));
        let chain: Vec<_> = CertificateDer::pem_reader_iter(open(&self.chain)?)
            .collect::<Result<_, _>>()
            .with_context(|| format!("Couldn't read the certificate {}", self.chain.display()))?;
        if chain.is_empty() {
            bail!("There is no certificate in {}", self.chain.display());
        }
        let key = PrivateKeyDer::from_pem_reader(open(&self.key)?)
            .with_context(|| format!("Couldn't read the certificate's key {}", self.key.display()))?;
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
