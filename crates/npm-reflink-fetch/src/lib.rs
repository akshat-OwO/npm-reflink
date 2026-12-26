#![forbid(unsafe_code)]

mod connect;
mod dns;
mod handshake;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use npm_reflink_core::registry_client::{
    ClientSettings, RegistryClient, RegistryError, RegistryRequest, RegistryResponse,
};
use rustls::crypto::{
    SupportedKxGroup,
    ring::kx_group::{SECP256R1, SECP384R1, X25519},
};
use ureq::{
    Agent,
    config::{AutoHeaderValue, Config},
    tls::{RootCerts, TlsConfig, TlsProvider},
    unversioned::transport::{Connector as _, RustlsConnector},
};

pub use crate::handshake::{Handshake, HandshakeReporter};
use crate::{connect::RacingConnector, dns::CachingResolver, handshake::FirstHandshake};

const BUFFER_BYTES: usize = 64 * 1024;
const REQUEST_BUFFER_BYTES: usize = 16 * 1024;
const FIRST_KEY_SHARE_MOST_SERVERS_ACCEPT: [&dyn SupportedKxGroup; 3] = [X25519, SECP256R1, SECP384R1];

pub struct HttpClient {
    agent: Agent,
    connector: RacingConnector,
    first_handshake: FirstHandshake,
}

impl HttpClient {
    pub fn new(settings: ClientSettings) -> Self {
        Self::reporting(settings, Box::new(|_| {}))
    }

    pub fn reporting(settings: ClientSettings, report: HandshakeReporter) -> Self {
        let first_handshake = FirstHandshake::new(report);
        #[allow(
            deprecated,
            reason = "aws-lc-rs has not been built for every release target"
        )]
        let mut provider = rustls::crypto::ring::default_provider();
        provider.kx_groups = FIRST_KEY_SHARE_MOST_SERVERS_ACCEPT.to_vec();
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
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
            .tls_config(tls)
            .build();
        let connector = RacingConnector::default();
        let resolver = CachingResolver::new(connector.clone());
        let chained = connector
            .clone()
            .chain(RustlsConnector::default())
            .chain(first_handshake.clone());
        Self {
            agent: Agent::with_parts(config, chained, resolver),
            connector,
            first_handshake,
        }
    }
}

fn registry_error(err: &ureq::Error) -> RegistryError {
    let tls = match err {
        ureq::Error::Rustls(tls) => Some(tls),
        ureq::Error::Io(io) => io
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>()),
        _ => None,
    };
    if matches!(tls, Some(rustls::Error::InvalidCertificate(_))) {
        RegistryError::UntrustedCertificate(err.to_string())
    } else {
        RegistryError::Failed(err.to_string())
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
        let response = call.call().map_err(|err| registry_error(&err))?;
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
