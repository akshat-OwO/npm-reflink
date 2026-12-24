use super::*;

pub(super) const SHA512_DIGEST_LEN: usize = 64;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Integrity {
    digest: [u8; SHA512_DIGEST_LEN],
}

impl Integrity {
    pub fn parse(input: &str) -> Result<Self, StoreError> {
        parse_sri(input).map_err(|reason| StoreError::InvalidIntegrity {
            integrity: input.to_owned(),
            reason,
        })
    }

    pub const fn from_sha512_bytes(digest: [u8; SHA512_DIGEST_LEN]) -> Self {
        Self { digest }
    }

    pub const fn as_bytes(&self) -> &[u8; SHA512_DIGEST_LEN] {
        &self.digest
    }

    pub fn hex(&self) -> String {
        let mut out = String::with_capacity(SHA512_DIGEST_LEN * 2);
        for &byte in &self.digest {
            out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        out
    }

    pub(crate) fn from_hex(shard: &str, rest: &str) -> Option<Self> {
        if shard.len() + rest.len() != SHA512_DIGEST_LEN * 2 {
            return None;
        }
        let mut digits = shard.bytes().chain(rest.bytes()).map(hex_value);
        let mut digest = [0u8; SHA512_DIGEST_LEN];
        for slot in &mut digest {
            *slot = (digits.next()?? << 4) | digits.next()??;
        }
        Some(Self { digest })
    }

    pub fn to_sri(&self) -> String {
        format!("sha512-{}", BASE64_STANDARD.encode(self.digest))
    }
}

impl FromStr for Integrity {
    type Err = StoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Integrity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sha512-{}", BASE64_STANDARD.encode(self.digest))
    }
}

impl fmt::Debug for Integrity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Integrity").field(&self.to_sri()).finish()
    }
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

#[derive(Debug, Error)]
pub enum IntegrityError {
    #[error("SRI string is empty")]
    Empty,

    #[error("malformed SRI token `{token}`")]
    MalformedToken { token: String },

    #[error("no sha512 integrity entry found (found: {algorithms})")]
    UnsupportedAlgorithm { algorithms: String },

    #[error("malformed base64 in sha512 digest: {0}")]
    InvalidBase64(#[from] base64::DecodeError),

    #[error("invalid sha512 digest length: expected {SHA512_DIGEST_LEN} bytes, got {actual}")]
    InvalidDigestLength { actual: usize },
}

fn parse_sri(input: &str) -> Result<Integrity, IntegrityError> {
    let mut selected: Option<[u8; SHA512_DIGEST_LEN]> = None;
    let mut unsupported_algos: Vec<&str> = Vec::new();
    let mut saw_any = false;

    for token in input.split_ascii_whitespace() {
        saw_any = true;
        let Some((algo, rest)) = token.split_once('-') else {
            return Err(IntegrityError::MalformedToken {
                token: token.to_owned(),
            });
        };

        if algo.is_empty() || !algo.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(IntegrityError::MalformedToken {
                token: token.to_owned(),
            });
        }

        let digest_b64 = rest.split_once('?').map_or(rest, |(b64, _)| b64);
        if digest_b64.is_empty() {
            return Err(IntegrityError::MalformedToken {
                token: token.to_owned(),
            });
        }

        if algo == "sha512" {
            let decoded = BASE64_STANDARD.decode(digest_b64)?;
            let actual = decoded.len();
            let digest: [u8; SHA512_DIGEST_LEN] = decoded
                .try_into()
                .map_err(|_| IntegrityError::InvalidDigestLength { actual })?;
            if selected.is_none() {
                selected = Some(digest);
            }
        } else if !unsupported_algos.contains(&algo) {
            unsupported_algos.push(algo);
        }
    }

    if let Some(digest) = selected {
        return Ok(Integrity::from_sha512_bytes(digest));
    }

    if !saw_any {
        return Err(IntegrityError::Empty);
    }

    Err(IntegrityError::UnsupportedAlgorithm {
        algorithms: unsupported_algos.join(", "),
    })
}
