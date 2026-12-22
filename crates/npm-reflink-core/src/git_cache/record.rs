use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};

use crate::store::Integrity;

const WARNINGS_TOKEN_PREFIX: &str = "warnings-";

pub type PackWarning = Vec<String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRecord {
    pub integrity: Integrity,
    pub warnings: Vec<PackWarning>,
}

impl GitRecord {
    pub(super) fn render(&self) -> serde_json::Result<String> {
        let sri = self.integrity.to_sri();
        if self.warnings.is_empty() {
            return Ok(sri);
        }
        let warnings = BASE64_STANDARD.encode(serde_json::to_vec(&self.warnings)?);
        Ok(format!("{sri} {WARNINGS_TOKEN_PREFIX}{warnings}"))
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        let integrity = Integrity::parse(value).ok()?;
        let warnings = match value
            .split_ascii_whitespace()
            .find_map(|token| token.strip_prefix(WARNINGS_TOKEN_PREFIX))
        {
            Some(encoded) => serde_json::from_slice(&BASE64_STANDARD.decode(encoded).ok()?).ok()?,
            None => Vec::new(),
        };
        Some(Self {
            integrity,
            warnings,
        })
    }
}
