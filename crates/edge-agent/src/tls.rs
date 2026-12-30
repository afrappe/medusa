use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hyper_util::rt::TokioIo;
use proto::telemetry_service_client::TelemetryServiceClient;
use rustls::RootCertStore;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use crate::error::AgentError;

#[derive(Clone, Debug)]
pub struct AgentTlsConfig {
    pub server_name: String,
    pub ca_cert_path: PathBuf,
    pub client_cert_path: PathBuf,
    pub client_key_path: PathBuf,
}

/// Builds a strict TLS 1.3 `rustls::ClientConfig` with mandatory client authentication (mTLS)
/// and server certificate verification against `ca_cert_path`.
pub fn build_mtls_client_config(
    config: &AgentTlsConfig,
) -> Result<Arc<rustls::ClientConfig>, AgentError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());

    let ca_certs = load_certs(&config.ca_cert_path)?;
    let mut root_store = RootCertStore::empty();
    for cert in ca_certs {
        root_store.add(cert)?;
    }

    let client_certs = load_certs(&config.client_cert_path)?;
    let client_key = PrivateKeyDer::from_pem_file(&config.client_key_path).map_err(|source| {
        AgentError::PemRead {
            path: config.client_key_path.clone(),
            source,
        }
    })?;

    let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(root_store)
        .with_client_auth_cert(client_certs, client_key)?;

    tls_config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(tls_config))
}

/// Establishes an HTTP/2 Tonic `Channel` protected by strict TLS 1.3 mTLS.
pub async fn connect_mtls_channel(
    server_uri: &str,
    tls: &AgentTlsConfig,
) -> Result<Channel, AgentError> {
    let tls_config = build_mtls_client_config(tls)?;
    let server_name = ServerName::try_from(tls.server_name.clone()).map_err(|err| {
        AgentError::InvalidServerName {
            name: tls.server_name.clone(),
            reason: err.to_string(),
        }
    })?;

    let connector = TlsConnector::from(tls_config);

    let channel = Endpoint::from_shared(server_uri.to_owned())?
        .connect_with_connector(service_fn(move |uri: Uri| {
            let connector = connector.clone();
            let server_name = server_name.clone();
            async move {
                let host = uri.host().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing host in server URI")
                })?;
                let port = uri.port_u16().unwrap_or(443);

                let tcp_stream = TcpStream::connect((host, port)).await?;
                let tls_stream = connector.connect(server_name, tcp_stream).await?;
                Ok::<_, io::Error>(TokioIo::new(tls_stream))
            }
        }))
        .await?;

    Ok(channel)
}

/// Connects a `TelemetryServiceClient` over strict TLS 1.3 mTLS.
pub async fn connect_telemetry_client(
    server_uri: &str,
    tls: &AgentTlsConfig,
) -> Result<TelemetryServiceClient<Channel>, AgentError> {
    let channel = connect_mtls_channel(server_uri, tls).await?;
    Ok(TelemetryServiceClient::new(channel))
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, AgentError> {
    let certs: Result<Vec<_>, _> = CertificateDer::pem_file_iter(path)
        .map_err(|source| AgentError::PemRead {
            path: path.to_path_buf(),
            source,
        })?
        .collect();

    let certs = certs.map_err(|source| AgentError::PemRead {
        path: path.to_path_buf(),
        source,
    })?;

    if certs.is_empty() {
        return Err(AgentError::EmptyCertFile(path.to_path_buf()));
    }

    Ok(certs)
}
