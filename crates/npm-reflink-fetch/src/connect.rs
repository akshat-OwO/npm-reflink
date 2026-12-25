use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Read as _, Write as _},
    net::{SocketAddr, TcpStream},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use ureq::{
    Error,
    unversioned::transport::{
        Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
    },
};

const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(250);
const LAST_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Default)]
pub(crate) struct RacingConnector {
    reached: Mutex<BTreeSet<SocketAddr>>,
}

impl RacingConnector {
    fn connect_to_any(&self, addresses: &[SocketAddr]) -> io::Result<TcpStream> {
        let mut order: Vec<SocketAddr> = addresses.to_vec();
        {
            let reached = self.reached.lock().unwrap_or_else(PoisonError::into_inner);
            order.sort_by_key(|address| !reached.contains(address));
        }
        let mut failure = io::Error::from(io::ErrorKind::ConnectionRefused);
        let last = order.len().saturating_sub(1);
        for (at, address) in order.iter().enumerate() {
            let timeout = if at == last {
                LAST_ATTEMPT_TIMEOUT
            } else {
                ATTEMPT_TIMEOUT
            };
            match TcpStream::connect_timeout(address, timeout) {
                Ok(stream) => {
                    self.reached
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(*address);
                    return Ok(stream);
                }
                Err(err) => failure = err,
            }
        }
        Err(failure)
    }
}

impl Connector for RacingConnector {
    type Out = SocketTransport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        let stream = self.connect_to_any(&details.addrs)?;
        stream.set_nodelay(true)?;
        Ok(Some(SocketTransport {
            stream,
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
    stream: TcpStream,
    buffers: LazyBuffers,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl SocketTransport {
    fn probe(&mut self) -> io::Result<bool> {
        self.stream.set_nonblocking(true)?;
        let mut byte = [0];
        let idle = matches!(
            self.stream.read(&mut byte),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        );
        self.stream.set_nonblocking(false)?;
        Ok(idle)
    }
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

impl Transport for SocketTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let timeout = timeout.for_write();
        let limit = timeout.not_zero().map(|limit| *limit);
        if limit != self.write_timeout {
            self.stream.set_write_timeout(limit)?;
            self.write_timeout = limit;
        }
        let output = self.buffers.output().get(..amount).unwrap_or_default();
        self.stream.write_all(output).map_err(|err| {
            if is_timeout(&err) {
                Error::Timeout(timeout.reason)
            } else {
                Error::Io(err)
            }
        })
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let timeout = timeout.for_read();
        let limit = timeout.not_zero().map(|limit| *limit);
        if limit != self.read_timeout {
            self.stream.set_read_timeout(limit)?;
            self.read_timeout = limit;
        }
        let read = loop {
            match self.stream.read(self.buffers.input_append_buf()) {
                Ok(read) => break read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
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
