#![forbid(unsafe_code)]

mod connect;
mod dns;
mod handshake;
#[cfg(test)]
mod tests;
mod tls;
#[cfg(test)]
mod tls_tests;

use npm_reflink_core::registry_client::{
    ClientSettings, RegistryClient, RegistryError, RegistryRequest, RegistryResponse,
};
use rustls::RootCertStore;
use ureq::{
    Agent,
    config::{AutoHeaderValue, Config},
    unversioned::transport::Connector as _,
};
use webpki_roots::TLS_SERVER_ROOTS;

pub use crate::handshake::{Handshake, HandshakeReporter};
use crate::{
    connect::RacingConnector,
    dns::CachingResolver,
    handshake::FirstHandshake,
    tls::{TlsConnector, UntrustedChain},
};

const BUFFER_BYTES: usize = 64 * 1024;
const REQUEST_BUFFER_BYTES: usize = 16 * 1024;

pub fn built_in_roots_digest() -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    for root in TLS_SERVER_ROOTS {
        let limits = root.name_constraints.as_deref().unwrap_or_default();
        for part in [&*root.subject, &*root.subject_public_key_info, limits] {
            digest.update(&part.len().to_le_bytes());
            digest.update(part);
        }
    }
    *digest.finalize().as_bytes()
}

pub struct HttpClient {
    agent: Agent,
    connector: RacingConnector,
    first_handshake: FirstHandshake,
}

impl HttpClient {
    pub fn new(settings: ClientSettings) -> Result<Self, RegistryError> {
        Self::reporting(settings, Box::new(|_| {}))
    }

    pub fn reporting(
        settings: ClientSettings,
        report: HandshakeReporter,
    ) -> Result<Self, RegistryError> {
        let roots = RootCertStore {
            roots: TLS_SERVER_ROOTS.to_vec(),
        };
        Self::trusting(roots, settings, report)
    }

    fn trusting(
        roots: RootCertStore,
        settings: ClientSettings,
        report: HandshakeReporter,
    ) -> Result<Self, RegistryError> {
        let first_handshake = FirstHandshake::new(report);
        let config = Config::builder()
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent(AutoHeaderValue::None)
            .accept(AutoHeaderValue::None)
            .accept_encoding(AutoHeaderValue::None)
            .timeout_resolve(Some(settings.timeout))
            .timeout_connect(Some(settings.timeout))
            .timeout_send_request(Some(settings.timeout))
            .timeout_recv_response(Some(settings.timeout))
            .timeout_per_read(Some(settings.timeout))
            .timeout_per_write(Some(settings.timeout))
            .input_buffer_size(BUFFER_BYTES)
            .output_buffer_size(REQUEST_BUFFER_BYTES)
            .max_idle_connections(settings.max_sockets.saturating_mul(4).max(64))
            .max_idle_connections_per_host(settings.max_sockets)
            .build();
        let connector = RacingConnector::default();
        let resolver = CachingResolver::new(connector.clone());
        let tls =
            TlsConnector::new(roots, first_handshake.clone()).map_err(RegistryError::Failed)?;
        let chained = connector.clone().chain(tls);
        Ok(Self {
            agent: Agent::with_parts(config, chained, resolver),
            connector,
            first_handshake,
        })
    }
}

fn registry_error(err: ureq::Error) -> RegistryError {
    match err {
        ureq::Error::Other(other) => match other.downcast::<UntrustedChain>() {
            Ok(chain) => RegistryError::UntrustedCertificate {
                reason: chain.reason,
                presented: chain.presented,
            },
            Err(other) => RegistryError::Failed(other.to_string()),
        },
        err => RegistryError::Failed(err.to_string()),
    }
}

impl RegistryClient for HttpClient {
    fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
        if self.connector.is_cancelled() {
            return Err(RegistryError::Failed("download cancelled".to_owned()));
        }
        self.first_handshake.starts_for(&request.url);
        let mut call = self
            .agent
            .get(&request.url)
            .header("accept", "*/*")
            .header("accept-encoding", "gzip,deflate");
        for (name, value) in &request.headers {
            call = call.header(*name, value);
        }
        let response = call.call().map_err(registry_error)?;
        let (parts, body) = response.into_parts();
        let mut headers = Vec::with_capacity(parts.headers.len());
        for (name, value) in &parts.headers {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            headers.push((name.as_str().to_owned(), value));
        }
        Ok(RegistryResponse {
            status: parts.status.as_u16(),
            headers,
            body: Box::new(body.into_reader()),
        })
    }

    fn cancel(&self) {
        self.connector.cancel();
    }
}
