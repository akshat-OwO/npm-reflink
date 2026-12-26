use std::{fmt, io::Read, sync::Arc, time::Duration};

use thiserror::Error;

#[derive(Clone, PartialEq, Eq)]
pub struct RegistryRequest {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub stays_on_host: bool,
}

impl fmt::Debug for RegistryRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| {
                let shown = if matches!(
                    *name,
                    "authorization" | "proxy-authorization" | "cookie" | "npm-otp"
                ) {
                    "[REDACTED]"
                } else {
                    value.as_str()
                };
                (*name, shown)
            })
            .collect();
        f.debug_struct("RegistryRequest")
            .field("url", &self.url)
            .field("headers", &redacted)
            .field("stays_on_host", &self.stays_on_host)
            .finish()
    }
}

pub struct RegistryResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientSettings {
    pub max_sockets: usize,
    pub timeout: Duration,
}

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("{0}")]
    Failed(String),
    #[error("{reason}")]
    UntrustedCertificate {
        reason: String,
        presented: Vec<Vec<u8>>,
    },
}

pub trait RegistryClient: Send + Sync {
    fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError>;

    fn cancel(&self) {}
}

pub type SharedClient = Arc<dyn RegistryClient>;
