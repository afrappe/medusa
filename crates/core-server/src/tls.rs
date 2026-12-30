use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::server::WebPkiClientVerifier;
use rustls::RootCertStore;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::server::Connected;
use tracing::{debug, warn};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

use crate::error::ServerError;

/// Verified client identity extracted strictly from the X.509 Subject Alternative Name (SAN).
#[derive(Clone, Debug)]
pub struct MtlsConnectInfo {
    pub node_id: String,
    pub remote_addr: SocketAddr,
}

/// Wrapper around a TLS 1.3 mTLS stream exposing `MtlsConnectInfo` to Tonic handlers.
pub struct MtlsStream {
    inner: TlsStream<TcpStream>,
    connect_info: MtlsConnectInfo,
}

impl Connected for MtlsStream {
    type ConnectInfo = MtlsConnectInfo;

    fn connect_info(&self) -> Self::ConnectInfo {
        self.connect_info.clone()
    }
}

impl AsyncRead for MtlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for MtlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Builds a strict TLS 1.3 `rustls::ServerConfig` requiring client certificates signed by `ca_cert_path`.
pub fn build_mtls_server_config(
    ca_cert_path: &Path,
    server_cert_path: &Path,
    server_key_path: &Path,
) -> Result<Arc<rustls::ServerConfig>, ServerError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());

    let ca_certs = load_certs(ca_cert_path)?;
    let mut root_store = RootCertStore::empty();
    for cert in ca_certs {
        root_store.add(cert)?;
    }

    let client_verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(root_store), Arc::clone(&provider))
            .build()?;

    let server_certs = load_certs(server_cert_path)?;
    let server_key =
        PrivateKeyDer::from_pem_file(server_key_path).map_err(|source| ServerError::PemRead {
            path: server_key_path.to_path_buf(),
            source,
        })?;

    let mut tls_config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(server_certs, server_key)?;

    tls_config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(tls_config))
}

/// Extracts `node_id` strictly from the X.509 certificate's Subject Alternative Name (SAN) extension.
/// Prioritizes `DNSName`, falling back to `URI` if no `DNSName` is present.
pub fn extract_node_id_from_der(cert_der: &[u8]) -> Result<String, ServerError> {
    let (_, cert) = X509Certificate::from_der(cert_der)
        .map_err(|err| ServerError::InvalidClientCert(err.to_string()))?;

    let san_ext = cert
        .subject_alternative_name()
        .map_err(|err| ServerError::InvalidClientCert(err.to_string()))?
        .ok_or(ServerError::MissingClientSan)?;

    let mut uri_fallback: Option<String> = None;

    for name in &san_ext.value.general_names {
        match name {
            GeneralName::DNSName(dns) if !dns.is_empty() => {
                return Ok((*dns).to_owned());
            }
            GeneralName::URI(uri) if !uri.is_empty() && uri_fallback.is_none() => {
                uri_fallback = Some((*uri).to_owned());
            }
            _ => {}
        }
    }

    uri_fallback.ok_or(ServerError::MissingClientSan)
}

/// Spawns an asynchronous mTLS acceptor feeding verified HTTP/2 streams through a bounded channel.
pub fn spawn_mtls_incoming(
    listener: TcpListener,
    tls_config: Arc<rustls::ServerConfig>,
    handshake_timeout: Duration,
    max_concurrent_handshakes: usize,
    accepted_queue_capacity: usize,
) -> ReceiverStream<Result<MtlsStream, io::Error>> {
    let (tx, rx) = mpsc::channel(accepted_queue_capacity.max(1));
    let acceptor = TlsAcceptor::from(tls_config);
    let handshake_slots = Arc::new(Semaphore::new(max_concurrent_handshakes.max(1)));

    tokio::spawn(async move {
        loop {
            let (tcp_stream, remote_addr) = match listener.accept().await {
                Ok(conn) => conn,
                Err(err) => {
                    warn!(error = %err, "TCP accept error");
                    continue;
                }
            };

            if tx.is_closed() {
                break;
            }

            let permit = match Arc::clone(&handshake_slots).try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    warn!(%remote_addr, "dropping connection: concurrent mTLS handshake limit reached");
                    continue;
                }
            };

            let acceptor = acceptor.clone();
            let tx = tx.clone();

            tokio::spawn(async move {
                let _permit = permit;
                let tls_result =
                    tokio::time::timeout(handshake_timeout, acceptor.accept(tcp_stream)).await;

                let tls_stream = match tls_result {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(err)) => {
                        warn!(%remote_addr, error = %err, "mTLS handshake rejected");
                        return;
                    }
                    Err(_) => {
                        warn!(%remote_addr, "mTLS handshake timed out");
                        return;
                    }
                };

                let node_id = {
                    let (_, server_conn) = tls_stream.get_ref();
                    let Some(leaf) = server_conn
                        .peer_certificates()
                        .and_then(|certs| certs.first())
                    else {
                        warn!(%remote_addr, "mTLS peer presented no leaf certificate");
                        return;
                    };

                    match extract_node_id_from_der(leaf.as_ref()) {
                        Ok(id) => id,
                        Err(err) => {
                            warn!(%remote_addr, error = %err, "rejecting mTLS client without valid SAN");
                            return;
                        }
                    }
                };

                debug!(%remote_addr, %node_id, "mTLS handshake succeeded");
                let mtls_stream = MtlsStream {
                    inner: tls_stream,
                    connect_info: MtlsConnectInfo {
                        node_id,
                        remote_addr,
                    },
                };

                if tx.send(Ok(mtls_stream)).await.is_err() {
                    debug!(%remote_addr, "server incoming channel closed before stream delivery");
                }
            });
        }
    });

    ReceiverStream::new(rx)
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, ServerError> {
    let certs: Result<Vec<_>, _> = CertificateDer::pem_file_iter(path)
        .map_err(|source| ServerError::PemRead {
            path: path.to_path_buf(),
            source,
        })?
        .collect();

    let certs = certs.map_err(|source| ServerError::PemRead {
        path: path.to_path_buf(),
        source,
    })?;

    if certs.is_empty() {
        return Err(ServerError::EmptyCertFile(path.to_path_buf()));
    }

    Ok(certs)
}
