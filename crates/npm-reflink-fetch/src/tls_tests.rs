use std::{
    io::{Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use npm_reflink_core::registry_client::{
    ClientSettings, RegistryClient as _, RegistryError, RegistryRequest,
};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls::{
    HandshakeKind, RootCertStore, ServerConfig, ServerConnection, Stream,
    crypto::{
        SupportedKxGroup,
        ring::kx_group::{SECP256R1, SECP384R1, X25519},
    },
    pki_types::{CertificateDer, PrivateKeyDer},
};

use crate::{Handshake, HttpClient};

struct Identity {
    root: CertificateDer<'static>,
    leaf: CertificateDer<'static>,
    key: KeyPair,
}

fn identity() -> Identity {
    let root_key = KeyPair::generate().unwrap();
    let mut root = CertificateParams::default();
    root.distinguished_name
        .push(DnType::CommonName, "Test Root");
    root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root_certificate = root.self_signed(&root_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&key, &Issuer::new(root, root_key))
        .unwrap();
    Identity {
        root: root_certificate.der().clone(),
        leaf: leaf.der().clone(),
        key,
    }
}

fn serve_once(
    identity: &Identity,
    groups: &[&'static dyn SupportedKxGroup],
) -> (String, JoinHandle<Option<HandshakeKind>>) {
    #[allow(deprecated, reason = "the client uses the same provider")]
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = groups.to_vec();
    let key = PrivateKeyDer::try_from(identity.key.serialize_der()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![identity.leaf.clone(), identity.root.clone()], key)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/a.tgz", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut connection = ServerConnection::new(Arc::new(config)).unwrap();
        let mut stream = Stream::new(&mut connection, &mut socket);
        let mut head = [0; 1024];
        if stream.read(&mut head).is_err() {
            return None;
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        connection.handshake_kind()
    });
    (url, server)
}

fn client(root: &CertificateDer<'static>) -> (HttpClient, Arc<Mutex<Vec<Handshake>>>) {
    let mut store = RootCertStore::empty();
    store.add(root.clone()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reports = Arc::clone(&seen);
    let settings = ClientSettings {
        max_sockets: 1,
        timeout: Duration::from_secs(10),
    };
    let client = HttpClient::trusting(
        store,
        settings,
        Box::new(move |handshake| reports.lock().unwrap().push(handshake)),
    )
    .unwrap();
    (client, seen)
}

fn request(url: String) -> RegistryRequest {
    RegistryRequest {
        url,
        headers: Vec::new(),
        stays_on_host: false,
    }
}

#[test]
fn every_common_key_exchange_works_and_x25519_needs_no_retry() {
    let identity = identity();
    let any: &[&dyn SupportedKxGroup] = &[X25519, SECP256R1, SECP384R1];
    for (name, groups, kind) in [
        ("X25519", &any[..1], HandshakeKind::Full),
        (
            "P-256",
            &any[1..2],
            HandshakeKind::FullWithHelloRetryRequest,
        ),
        ("P-384", &any[2..], HandshakeKind::FullWithHelloRetryRequest),
    ] {
        let (url, server) = serve_once(&identity, groups);
        let (client, seen) = client(&identity.root);
        let mut body = String::new();
        client
            .get(&request(url))
            .unwrap()
            .body
            .read_to_string(&mut body)
            .unwrap();
        assert_eq!(body, "ok", "{name}");
        assert_eq!(server.join().unwrap(), Some(kind), "{name}");
        assert_eq!(
            *seen.lock().unwrap(),
            [Handshake::Started, Handshake::Trusted],
            "{name}"
        );
    }
}

#[test]
fn a_rejected_certificate_comes_with_the_presented_chain() {
    let trusted = identity();
    let presented = identity();
    let (client, seen) = client(&trusted.root);
    let (url, server) = serve_once(&presented, &[X25519]);
    let Err(RegistryError::UntrustedCertificate {
        reason,
        presented: chain,
    }) = client.get(&request(url))
    else {
        panic!("the certificate was accepted");
    };
    assert!(reason.starts_with("invalid peer certificate"), "{reason}");
    assert_eq!(chain, [presented.leaf.to_vec(), presented.root.to_vec()]);
    assert_eq!(server.join().unwrap(), None);
    assert_eq!(*seen.lock().unwrap(), [Handshake::Started]);
}
