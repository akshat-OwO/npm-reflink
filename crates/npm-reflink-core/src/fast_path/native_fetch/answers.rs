use std::{
    collections::BTreeMap,
    fmt,
    io::{self, Read},
    path::Path,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::SystemTime,
};

use base64::{Engine as _, prelude::BASE64_STANDARD as BASE64};

use crate::{
    cacache::{CachedAnswer, REQUEST_CACHE_KEY_PREFIX, read_index_entry},
    fast_path::result::UntrustedServer,
    registry_client::{RegistryClient, RegistryError, RegistryRequest, RegistryResponse},
};

const MOST_REDIRECTS: usize = 20;
const REDIRECT_DRAIN_BYTES: u64 = 64 * 1024;

#[derive(Clone)]
pub(super) struct OriginSlots {
    inner: Arc<(Mutex<OriginState>, Condvar)>,
}

struct OriginState {
    limit: usize,
    in_flight: BTreeMap<String, usize>,
    cancelled: bool,
}

pub(super) struct OriginPermit {
    slots: OriginSlots,
    origin: String,
}

impl OriginSlots {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(OriginState {
                    limit: limit.max(1),
                    in_flight: BTreeMap::new(),
                    cancelled: false,
                }),
                Condvar::new(),
            )),
        }
    }

    pub(super) fn acquire(&self, origin: String) -> Option<OriginPermit> {
        let (lock, notify) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.cancelled && state.in_flight.get(&origin).copied().unwrap_or(0) >= state.limit
        {
            state = notify.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        if state.cancelled {
            return None;
        }
        *state.in_flight.entry(origin.clone()).or_insert(0) += 1;
        Some(OriginPermit {
            slots: self.clone(),
            origin,
        })
    }

    pub(super) fn cancel(&self) {
        let (lock, notify) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.cancelled = true;
        notify.notify_all();
    }
}

impl Drop for OriginPermit {
    fn drop(&mut self) {
        let (lock, notify) = &*self.slots.inner;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = state.in_flight.get_mut(&self.origin) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_flight.remove(&self.origin);
            }
        }
        notify.notify_all();
    }
}

struct PermittedBody {
    inner: Box<dyn Read + Send>,
    _permit: OriginPermit,
}

impl Read for PermittedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

const KEPT_RESPONSE_HEADERS: [&str; 12] = [
    "cache-control",
    "content-encoding",
    "content-language",
    "content-type",
    "date",
    "etag",
    "expires",
    "last-modified",
    "link",
    "location",
    "pragma",
    "vary",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Failure {
    Refused {
        code: String,
    },
    Untrusted {
        server: UntrustedServer,
        asked_origin: String,
        reason: String,
    },
    Unsupported(String),
}

impl Failure {
    pub(super) fn wrong_content() -> Self {
        Self::Refused {
            code: "EINTEGRITY".to_owned(),
        }
    }
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self::Unsupported(reason)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { code } => f.write_str(code),
            Self::Untrusted { reason, .. } | Self::Unsupported(reason) => f.write_str(reason),
        }
    }
}

pub(super) struct Tarball {
    pub(super) redirects: Vec<CachedAnswer>,
    pub(super) url: String,
    pub(super) answer: Option<CachedAnswer>,
    pub(super) body: Box<dyn Read + Send>,
}

pub(super) fn request_tarball(
    client: &dyn RegistryClient,
    cacache_dir: &Path,
    slots: &OriginSlots,
    mut request: RegistryRequest,
) -> Result<Tarball, Failure> {
    let mut redirects = Vec::new();
    let asked = request.url.clone();
    for _ in 0..=MOST_REDIRECTS {
        let key = format!("{REQUEST_CACHE_KEY_PREFIX}{}", request.url);
        match read_index_entry(cacache_dir, &key) {
            Ok(None) => {}
            Ok(Some(_)) => return Err("npm's cache has an answer for the URL".to_owned().into()),
            Err(err) => return Err(format!("npm's cache can't be read: {err}").into()),
        }
        let origin = request_origin_key(&request.url)
            .ok_or_else(|| "the request URL is not a plain URL".to_owned())?;
        let permit = slots
            .acquire(origin.clone())
            .ok_or_else(|| "download cancelled".to_owned())?;
        let RegistryResponse {
            status,
            headers,
            body,
        } = client.get(&request).map_err(|err| match err {
            RegistryError::Failed(reason) => Failure::Unsupported(reason),
            RegistryError::UntrustedCertificate { reason, presented } => Failure::Untrusted {
                server: UntrustedServer {
                    origin,
                    certificates: presented.iter().map(|der| BASE64.encode(der)).collect(),
                    node_trusted_record: None,
                },
                asked_origin: request_origin_key(&asked).unwrap_or_default(),
                reason,
            },
        })?;
        let headers = joined(headers)?;
        match status {
            200 => {
                let answer = cached_answer(&request, status, &headers)?;
                return Ok(Tarball {
                    redirects,
                    url: request.url,
                    answer,
                    body: Box::new(PermittedBody {
                        inner: body,
                        _permit: permit,
                    }),
                });
            }
            301 | 302 | 303 | 307 | 308 => {
                let _ = io::copy(&mut body.take(REDIRECT_DRAIN_BYTES), &mut io::sink());
                drop(permit);
                let target = headers
                    .get("location")
                    .and_then(|location| redirect_target(&request.url, location))
                    .ok_or_else(|| "the redirect is not to a plain URL".to_owned())?;
                if matches!(status, 301 | 308) {
                    let mut headers = headers;
                    headers.insert("location".to_owned(), target.clone());
                    redirects.extend(cached_answer(&request, status, &headers)?);
                }
                let Some((from_scheme, from_host, from_port)) = url_origin(&request.url) else {
                    return Err("the redirect source is not a plain URL".to_owned().into());
                };
                let Some((to_scheme, to_host, to_port)) = url_origin(&target) else {
                    return Err("the redirect is not to a plain URL".to_owned().into());
                };
                if from_host != to_host {
                    if request.stays_on_host {
                        return Err("npm may follow the redirect through a proxy"
                            .to_owned()
                            .into());
                    }
                    request.headers.retain(|(name, _)| *name != "authorization");
                } else if from_scheme != to_scheme || from_port != to_port {
                    if request.stays_on_host {
                        return Err("npm may follow the redirect through a proxy"
                            .to_owned()
                            .into());
                    }
                    if request
                        .headers
                        .iter()
                        .any(|(name, _)| *name == "authorization")
                    {
                        return Err("the redirect changes scheme or port with credentials"
                            .to_owned()
                            .into());
                    }
                }
                request.url = target;
            }
            status if (400..500).contains(&status) && !matches!(status, 408 | 429) => {
                return Err(Failure::Refused {
                    code: format!("E{status}"),
                });
            }
            status => return Err(format!("the registry answered {status}").into()),
        }
    }
    Err("too many redirects".to_owned().into())
}

fn joined(headers: Vec<(String, String)>) -> Result<BTreeMap<String, String>, String> {
    let mut joined: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in headers {
        if !value
            .bytes()
            .all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
        {
            return Err(format!("the `{name}` header is not plain text"));
        }
        joined
            .entry(name.to_ascii_lowercase())
            .and_modify(|all| {
                all.push_str(", ");
                all.push_str(&value);
            })
            .or_insert(value);
    }
    Ok(joined)
}

fn tokens(value: Option<&String>) -> impl Iterator<Item = String> + '_ {
    value
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
}

fn cached_answer(
    request: &RegistryRequest,
    status: u16,
    headers: &BTreeMap<String, String>,
) -> Result<Option<CachedAnswer>, String> {
    if tokens(headers.get("content-encoding")).any(|token| token != "identity") {
        return Err("the answer is encoded".to_owned());
    }
    if forbids_storing(headers.get("cache-control")) {
        return Ok(None);
    }
    let mut request_headers = BTreeMap::new();
    for name in tokens(headers.get("vary")) {
        let sent = request.headers.iter().find(|(sent, _)| *sent == name);
        let value = match sent {
            Some((_, value)) => value.clone(),
            None if name == "connection" => "keep-alive".to_owned(),
            None => continue,
        };
        request_headers.insert(name, value);
    }
    let response_headers = KEPT_RESPONSE_HEADERS
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), headers.get(*name)?.clone())))
        .collect();
    Ok(Some(CachedAnswer {
        url: request.url.clone(),
        status,
        request_headers,
        response_headers,
        received: SystemTime::now(),
    }))
}

fn forbids_storing(cache_control: Option<&String>) -> bool {
    let directives: Vec<&str> = cache_control
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(|directive| directive.split('=').next().unwrap_or_default().trim())
        .collect();
    let has = |name: &str| directives.contains(&name);
    has("no-store") && !(has("pre-check") && has("post-check"))
}

fn split_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let slash = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(slash);
    Some((scheme, authority, path))
}

pub(super) fn request_origin_key(url: &str) -> Option<String> {
    let (scheme, host, port) = url_origin(url)?;
    Some(format!(
        "{}://{}:{port}",
        scheme.to_ascii_lowercase(),
        host.to_ascii_lowercase()
    ))
}

fn url_origin(url: &str) -> Option<(&str, &str, u16)> {
    let (scheme, authority, _) = split_url(url)?;
    let default_port = match scheme {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &authority[..=close + 1];
        let after = &rest[close + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, p.parse().ok()?)
    } else {
        (authority, default_port)
    };
    Some((scheme, host, port))
}

pub(super) fn redirect_target(from: &str, location: &str) -> Option<String> {
    let location = location.trim();
    let absolute = if location.starts_with('/') && !location.starts_with("//") {
        let (scheme, authority, _) = split_url(from)?;
        format!("{scheme}://{authority}{location}")
    } else {
        location.to_owned()
    };
    let (scheme, authority, path) = split_url(&absolute)?;
    let default_port = match scheme {
        "https" => ":443",
        "http" => ":80",
        _ => return None,
    };
    let authority = authority.strip_suffix(default_port).unwrap_or(authority);
    let named = authority
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        || authority.starts_with("127.0.0.1");
    let host_ok = named
        && authority.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b':')
        });
    let (path, query) = path.split_once('?').map_or((path, None), |(path, query)| {
        (path, Some(query).filter(|query| !query.is_empty()))
    });
    let path_ok = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@%/".contains(&b))
        && !path.split('/').any(|part| {
            matches!(
                part.to_ascii_lowercase().replace("%2e", ".").as_str(),
                "." | ".."
            )
        });
    let query_ok = query.is_none_or(|query| {
        query
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&()*+,;=:@%/?".contains(&b))
    });
    if !host_ok || !path_ok || !query_ok {
        return None;
    }
    let path = if path.is_empty() { "/" } else { path };
    let query = query.map_or_else(String::new, |query| format!("?{query}"));
    Some(format!("{scheme}://{authority}{path}{query}"))
}
