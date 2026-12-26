use std::{
    collections::BTreeMap,
    net::{SocketAddr, ToSocketAddrs as _},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use ureq::{
    Error,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::NextTimeout,
    },
};

use crate::connect::{RacingConnector, cancelled_error};

const MOST_ADDRESSES: usize = 8;
const POLL_EVERY: Duration = Duration::from_millis(10);

#[derive(Debug, Default)]
struct Lookup {
    ready: Mutex<Option<Vec<SocketAddr>>>,
    notify: Condvar,
}

#[derive(Debug)]
pub(crate) struct CachingResolver {
    hosts: Mutex<BTreeMap<String, Arc<Lookup>>>,
    connector: RacingConnector,
}

impl CachingResolver {
    pub(crate) fn new(connector: RacingConnector) -> Self {
        Self {
            hosts: Mutex::new(BTreeMap::new()),
            connector,
        }
    }
}

impl Resolver for CachingResolver {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        if self.connector.is_cancelled() {
            return Err(cancelled_error());
        }
        if timeout.after.is_zero() {
            return Err(Error::Timeout(timeout.reason));
        }
        let host = uri
            .scheme()
            .zip(uri.authority())
            .and_then(|(scheme, authority)| DefaultResolver::host_and_port(scheme, authority))
            .ok_or(Error::HostNotFound)?;
        let (lookup, start) = {
            let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
            match hosts.get(&host) {
                Some(existing) => (Arc::clone(existing), false),
                None => {
                    let created = Arc::new(Lookup::default());
                    hosts.insert(host.clone(), Arc::clone(&created));
                    (created, true)
                }
            }
        };
        if start {
            let target = Arc::clone(&lookup);
            let query = host.clone();
            let spawned = thread::Builder::new()
                .name("native-dns".to_owned())
                .spawn(move || {
                    let found = query
                        .to_socket_addrs()
                        .map(|iter| take_turns(iter.collect()))
                        .unwrap_or_default();
                    let mut ready = target.ready.lock().unwrap_or_else(PoisonError::into_inner);
                    *ready = Some(found);
                    target.notify.notify_all();
                });
            if spawned.is_err() {
                let found = host
                    .to_socket_addrs()
                    .map(|iter| take_turns(iter.collect()))
                    .unwrap_or_default();
                let mut ready = lookup.ready.lock().unwrap_or_else(PoisonError::into_inner);
                *ready = Some(found);
                lookup.notify.notify_all();
            }
        }
        let started = Instant::now();
        let limit = timeout.not_zero().map(|duration| *duration);
        let addresses = {
            let mut ready = lookup.ready.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(addresses) = ready.as_ref() {
                    break addresses.clone();
                }
                if self.connector.is_cancelled() {
                    return Err(cancelled_error());
                }
                let wait = match limit {
                    Some(total) => match total.checked_sub(started.elapsed()) {
                        Some(left) if !left.is_zero() => POLL_EVERY.min(left),
                        _ => return Err(Error::Timeout(timeout.reason)),
                    },
                    None => POLL_EVERY,
                };
                let (guard, _) = lookup
                    .notify
                    .wait_timeout(ready, wait)
                    .unwrap_or_else(PoisonError::into_inner);
                ready = guard;
            }
        };
        if self.connector.is_cancelled() {
            return Err(cancelled_error());
        }
        if addresses.is_empty() {
            return Err(Error::HostNotFound);
        }
        let mut resolved = self.empty();
        for address in addresses.iter().take(MOST_ADDRESSES) {
            resolved.push(*address);
        }
        Ok(resolved)
    }
}

pub(crate) fn take_turns(found: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let first_is_ipv6 = found.first().is_some_and(SocketAddr::is_ipv6);
    let (first, second): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|address| address.is_ipv6() == first_is_ipv6);
    let mut second = second.into_iter();
    let mut turns = Vec::new();
    for address in first {
        turns.push(address);
        turns.extend(second.next());
    }
    turns.extend(second);
    turns
}
