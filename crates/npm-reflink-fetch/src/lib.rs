#![forbid(unsafe_code)]

mod connect;
mod dns;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use npm_reflink_core::registry_client::{
    ClientSettings, RegistryClient, RegistryError, RegistryRequest, RegistryResponse, SharedClient,
};
use ureq::{
    Agent,
    config::{AutoHeaderValue, Config},
    tls::{RootCerts, TlsConfig, TlsProvider},
    unversioned::transport::{Connector as _, RustlsConnector},
};

use crate::{connect::RacingConnector, dns::CachingResolver};

const BUFFER_BYTES: usize = 64 * 1024;
const REQUEST_BUFFER_BYTES: usize = 16 * 1024;

pub struct HttpClient {
    agent: Agent,
    connector: RacingConnector,
}

impl HttpClient {
    pub fn new(settings: ClientSettings) -> Self {
        #[allow(
            deprecated,
            reason = "aws-lc-rs has not been built for every release target"
        )]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(provider)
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
        let chained = connector.clone().chain(RustlsConnector::default());
        Self {
            agent: Agent::with_parts(config, chained, resolver),
            connector,
        }
    }

    pub fn shared(settings: ClientSettings) -> SharedClient {
        Arc::new(Self::new(settings))
    }
}

impl RegistryClient for HttpClient {
    fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
        if self.connector.is_cancelled() {
            return Err(RegistryError("download cancelled".to_owned()));
        }
        let mut call = self
            .agent
            .get(&request.url)
            .header("accept", "*/*")
            .header("accept-encoding", "gzip,deflate");
        for (name, value) in &request.headers {
            call = call.header(*name, value);
        }
        let response = call.call().map_err(|err| RegistryError(err.to_string()))?;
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
