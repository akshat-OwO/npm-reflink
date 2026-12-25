use std::{io::Read, sync::Arc, time::Duration};

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryRequest {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub stays_on_host: bool,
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
#[error("{0}")]
pub struct RegistryError(pub String);

pub trait RegistryClient: Send + Sync {
    fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError>;
}

pub type SharedClient = Arc<dyn RegistryClient>;
