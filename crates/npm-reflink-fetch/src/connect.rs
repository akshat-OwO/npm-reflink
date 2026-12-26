use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Read as _, Write as _},
    net::{Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ureq::{
    Error,
    unversioned::transport::{
        Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
    },
};

const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(250);
const LAST_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);
const TOLERATES_REJECTED_TIMEOUT_UPDATE: bool = cfg!(target_os = "macos");

pub(crate) fn cancelled_error() -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "download cancelled",
    ))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RacingConnector {
    state: Arc<ConnectorState>,
}

#[derive(Debug, Default)]
struct ConnectorState {
    reached: Mutex<BTreeSet<SocketAddr>>,
    active: Mutex<Vec<Weak<TcpStream>>>,
    cancelled: AtomicBool,
}

impl RacingConnector {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    pub(crate) fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::SeqCst);
        let mut active = self
            .state
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for stream in active.drain(..) {
            if let Some(stream) = stream.upgrade() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }

    pub(crate) fn track(&self, stream: &Arc<TcpStream>) -> Result<(), Error> {
        let mut active = self
            .state
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.state.cancelled.load(Ordering::SeqCst) {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(cancelled_error());
        }
        active.retain(|entry| entry.strong_count() > 0);
        active.push(Arc::downgrade(stream));
        Ok(())
    }

    fn connect_to_any(
        &self,
        addresses: &[SocketAddr],
        overall: NextTimeout,
    ) -> Result<TcpStream, Error> {
        let overall = check_timeout(overall)?;
        let limit = overall.not_zero().map(|duration| *duration);
        let started = Instant::now();
        let mut order: Vec<SocketAddr> = addresses.to_vec();
        {
            let reached = self
                .state
                .reached
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            order.sort_by_key(|address| !reached.contains(address));
        }
        let mut failure: Option<Error> = None;
        let last = order.len().saturating_sub(1);
        for (at, address) in order.iter().enumerate() {
            if self.is_cancelled() {
                return Err(cancelled_error());
            }
            let step = if at == last {
                LAST_ATTEMPT_TIMEOUT
            } else {
                ATTEMPT_TIMEOUT
            };
            let timeout = match limit {
                Some(total) => match total.checked_sub(started.elapsed()) {
                    Some(left) if !left.is_zero() => step.min(left),
                    _ => return Err(Error::Timeout(overall.reason)),
                },
                None => step,
            };
            match TcpStream::connect_timeout(address, timeout) {
                Ok(stream) => {
                    if self.is_cancelled() {
                        let _ = stream.shutdown(Shutdown::Both);
                        return Err(cancelled_error());
                    }
                    self.state
                        .reached
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(*address);
                    return Ok(stream);
                }
                Err(err) if is_timeout(&err) => {
                    if self.is_cancelled() {
                        return Err(cancelled_error());
                    }
                    if limit.is_some_and(|total| started.elapsed() >= total) {
                        return Err(Error::Timeout(overall.reason));
                    }
                    failure = Some(Error::Timeout(overall.reason));
                }
                Err(err) => failure = Some(Error::Io(err)),
            }
        }
        if self.is_cancelled() {
            return Err(cancelled_error());
        }
        Err(failure.unwrap_or_else(|| Error::Io(io::Error::from(io::ErrorKind::ConnectionRefused))))
    }
}

impl Connector for RacingConnector {
    type Out = SocketTransport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        let stream = self.connect_to_any(&details.addrs, details.timeout)?;
        stream.set_nodelay(true)?;
        let stream = Arc::new(stream);
        self.track(&stream)?;
        Ok(Some(SocketTransport {
            stream,
            state: Arc::clone(&self.state),
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
            read_timeout: None,
            write_timeout: None,
        }))
    }
}

pub(crate) struct SocketTransport {
    stream: Arc<TcpStream>,
    state: Arc<ConnectorState>,
    buffers: LazyBuffers,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl SocketTransport {
    fn probe(&mut self) -> io::Result<bool> {
        if self.state.cancelled.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.stream.set_nonblocking(true)?;
        let mut byte = [0];
        let idle = matches!(
            (&*self.stream).read(&mut byte),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        );
        self.stream.set_nonblocking(false)?;
        Ok(idle)
    }
}

fn check_timeout(timeout: NextTimeout) -> Result<NextTimeout, Error> {
    if timeout.after.is_zero() {
        Err(Error::Timeout(timeout.reason))
    } else {
        Ok(timeout)
    }
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn update_timeout(
    previous: &mut Option<Duration>,
    limit: Option<Duration>,
    set: impl FnOnce(Option<Duration>) -> io::Result<()>,
) -> io::Result<()> {
    if limit == *previous {
        return Ok(());
    }
    match set(limit) {
        Ok(()) => *previous = limit,
        Err(err)
            if TOLERATES_REJECTED_TIMEOUT_UPDATE && err.kind() == io::ErrorKind::InvalidInput => {}
        Err(err) => return Err(err),
    }
    Ok(())
}

impl Transport for SocketTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        if self.state.cancelled.load(Ordering::SeqCst) {
            return Err(cancelled_error());
        }
        let timeout = check_timeout(timeout.for_write())?;
        let limit = timeout.not_zero().map(|limit| *limit);
        update_timeout(&mut self.write_timeout, limit, |limit| {
            self.stream.set_write_timeout(limit)
        })?;
        let output = self.buffers.output().get(..amount).unwrap_or_default();
        (&*self.stream).write_all(output).map_err(|err| {
            if self.state.cancelled.load(Ordering::SeqCst) {
                cancelled_error()
            } else if is_timeout(&err) {
                Error::Timeout(timeout.reason)
            } else {
                Error::Io(err)
            }
        })
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        if self.state.cancelled.load(Ordering::SeqCst) {
            return Err(cancelled_error());
        }
        let timeout = check_timeout(timeout.for_read())?;
        let limit = timeout.not_zero().map(|limit| *limit);
        update_timeout(&mut self.read_timeout, limit, |limit| {
            self.stream.set_read_timeout(limit)
        })?;
        let read = loop {
            match (&*self.stream).read(self.buffers.input_append_buf()) {
                Ok(read) => break read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                    if self.state.cancelled.load(Ordering::SeqCst) {
                        return Err(cancelled_error());
                    }
                }
                Err(_) if self.state.cancelled.load(Ordering::SeqCst) => {
                    return Err(cancelled_error());
                }
                Err(err) if is_timeout(&err) => return Err(Error::Timeout(timeout.reason)),
                Err(err) => return Err(Error::Io(err)),
            }
        };
        self.buffers.input_appended(read);
        Ok(read > 0)
    }

    fn is_open(&mut self) -> bool {
        self.probe().unwrap_or(false)
    }
}

impl fmt::Debug for SocketTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketTransport").finish_non_exhaustive()
    }
}
