use std::{
    fmt,
    io::{Read as _, Write as _},
    sync::{Arc, Mutex, PoisonError},
};

use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme,
    StreamOwned,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{
        CryptoProvider, SupportedKxGroup,
        ring::kx_group::{SECP256R1, SECP384R1, X25519},
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use ureq::{
    Error,
    unversioned::transport::{
        Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
        TransportAdapter,
        time::{Duration, Instant},
    },
};

use crate::handshake::FirstHandshake;

const FIRST_KEY_SHARE_MOST_SERVERS_ACCEPT: [&dyn SupportedKxGroup; 3] =
    [X25519, SECP256R1, SECP384R1];

#[derive(Debug)]
pub(crate) struct UntrustedChain {
    pub(crate) reason: String,
    pub(crate) presented: Vec<Vec<u8>>,
}

impl fmt::Display for UntrustedChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for UntrustedChain {}

#[derive(Clone, Debug)]
pub(crate) struct TlsConnector {
    config: Arc<ClientConfig>,
    verifier: Arc<WebPkiServerVerifier>,
    first_handshake: FirstHandshake,
}

impl TlsConnector {
    pub(crate) fn new(
        roots: RootCertStore,
        first_handshake: FirstHandshake,
    ) -> Result<Self, String> {
        #[allow(
            deprecated,
            reason = "aws-lc-rs has not been built for every release target"
        )]
        let mut provider = rustls::crypto::ring::default_provider();
        provider.kx_groups = FIRST_KEY_SHARE_MOST_SERVERS_ACCEPT.to_vec();
        let provider: Arc<CryptoProvider> = Arc::new(provider);
        let roots = Arc::new(roots);
        let verifier =
            WebPkiServerVerifier::builder_with_provider(Arc::clone(&roots), Arc::clone(&provider))
                .build()
                .map_err(|err| err.to_string())?;
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| err.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
            verifier,
            first_handshake,
        })
    }
}

impl<In: Transport> Connector<In> for TlsConnector {
    type Out = Either<In, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        if !details.needs_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let host = details.uri.host().unwrap_or_default();
        let name = ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']'))
            .map_err(|_| Error::Tls("invalid server name"))?
            .to_owned();
        let verifier = Arc::new(ChainKeeper {
            verifier: Arc::clone(&self.verifier),
            rejected: Mutex::default(),
        });
        let mut config = ClientConfig::clone(&self.config);
        config
            .dangerous()
            .set_certificate_verifier(Arc::clone(&verifier) as Arc<dyn ServerCertVerifier>);
        let mut conn = ClientConnection::new(Arc::new(config), name)?;
        let mut sock = TransportAdapter::new(transport.boxed(), Arc::clone(&details.current_time));
        let mut timeout = details.timeout;
        if let (Duration::Exact(limit), Instant::Exact(from)) = (timeout.after, details.now) {
            timeout.after = limit.saturating_sub(from.elapsed()).into();
        }
        sock.set_timeout(timeout);
        if let Err(err) = conn.complete_io(&mut sock) {
            return Err(verifier.rejection().unwrap_or_else(|| Error::from(err)));
        }
        self.first_handshake.succeeded();
        Ok(Some(Either::B(TlsTransport {
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
            stream: StreamOwned { conn, sock },
        })))
    }
}

pub(crate) struct TlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = self.buffers.output().get(..amount).unwrap_or_default();
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.stream.get_mut().set_timeout(timeout);
        let amount = self.stream.read(self.buffers.input_append_buf())?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsTransport").finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct ChainKeeper {
    verifier: Arc<WebPkiServerVerifier>,
    rejected: Mutex<Option<UntrustedChain>>,
}

impl ChainKeeper {
    fn rejection(&self) -> Option<Error> {
        self.rejected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .map(|chain| Error::Other(Box::new(chain)))
    }
}

impl ServerCertVerifier for ChainKeeper {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verdict = self.verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        if let Err(err @ rustls::Error::InvalidCertificate(_)) = &verdict {
            let presented = std::iter::once(end_entity)
                .chain(intermediates)
                .map(|certificate| certificate.to_vec())
                .collect();
            *self.rejected.lock().unwrap_or_else(PoisonError::into_inner) = Some(UntrustedChain {
                reason: err.to_string(),
                presented,
            });
        }
        verdict
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.verifier.supported_verify_schemes()
    }
}
