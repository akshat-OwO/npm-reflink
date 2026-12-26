use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{SocketAddr, TcpListener},
    thread,
    time::Duration,
};

use npm_reflink_core::registry_client::{ClientSettings, RegistryClient as _, RegistryRequest};

use crate::{HttpClient, dns::take_turns};

fn settings() -> ClientSettings {
    ClientSettings {
        max_sockets: 2,
        timeout: Duration::from_secs(10),
    }
}

#[test]
fn one_connection_serves_several_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut heads = Vec::new();
        for reply in [
            "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\ngone",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        ] {
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut head).unwrap() > 0);
            }
            heads.push(head.to_ascii_lowercase());
            reader.get_mut().write_all(reply.as_bytes()).unwrap();
        }
        heads
    });
    let client = HttpClient::new(settings()).unwrap();
    let mut answers = Vec::new();
    for path in ["one", "two"] {
        let mut response = client
            .get(&RegistryRequest {
                url: format!("http://{address}/{path}"),
                headers: vec![("user-agent", "npm/11".to_owned())],
                stays_on_host: false,
            })
            .unwrap();
        let mut body = String::new();
        response.body.read_to_string(&mut body).unwrap();
        answers.push((response.status, body));
    }
    assert_eq!(
        answers,
        [(404, "gone".to_owned()), (200, "abcde".to_owned())]
    );
    for head in server.join().unwrap() {
        assert_eq!(head.matches("user-agent:").count(), 1, "{head}");
        assert!(head.contains("user-agent: npm/11\r\n"), "{head}");
        assert!(head.contains("accept-encoding: gzip,deflate\r\n"), "{head}");
    }
}

#[test]
fn a_short_body_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = [0; 1024];
        assert!(stream.read(&mut head).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc")
            .unwrap();
    });
    let mut response = HttpClient::new(settings())
        .unwrap()
        .get(&RegistryRequest {
            url: format!("http://{address}/a.tgz"),
            headers: Vec::new(),
            stays_on_host: false,
        })
        .unwrap();
    server.join().unwrap();
    assert!(response.body.read_to_end(&mut Vec::new()).is_err());
}

#[test]
fn address_families_take_turns() {
    let parse = |raw: &[&str]| -> Vec<SocketAddr> {
        raw.iter().map(|address| address.parse().unwrap()).collect()
    };
    let found = parse(&["[::1]:1", "[::2]:1", "[::3]:1", "1.1.1.1:1", "1.1.1.2:1"]);
    let expected = parse(&["[::1]:1", "1.1.1.1:1", "[::2]:1", "1.1.1.2:1", "[::3]:1"]);
    assert_eq!(take_turns(found), expected);
}

#[test]
fn stalled_request_times_out_and_cancel_unblocks_it() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let done_server = Arc::clone(&done);
    let server = thread::spawn(move || {
        let mut sockets = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0; 1024];
            let _ = stream.read(&mut head);
            sockets.push(stream);
        }
        while !done_server.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(10));
        }
        drop(sockets);
    });

    let short = HttpClient::new(ClientSettings {
        max_sockets: 1,
        timeout: Duration::from_millis(150),
    })
    .unwrap();
    let err = short
        .get(&RegistryRequest {
            url: format!("http://{address}/stall"),
            headers: Vec::new(),
            stays_on_host: false,
        })
        .err()
        .expect("stalled request should time out");
    assert!(!err.to_string().is_empty());

    let client = Arc::new(
        HttpClient::new(ClientSettings {
            max_sockets: 1,
            timeout: Duration::from_secs(30),
        })
        .unwrap(),
    );
    let client_worker = Arc::clone(&client);
    let worker = thread::spawn(move || {
        client_worker.get(&RegistryRequest {
            url: format!("http://{address}/cancel"),
            headers: Vec::new(),
            stays_on_host: false,
        })
    });
    thread::sleep(Duration::from_millis(80));
    client.cancel();
    assert!(worker.join().unwrap().is_err());
    assert!(
        client
            .get(&RegistryRequest {
                url: format!("http://{address}/after-cancel"),
                headers: Vec::new(),
                stays_on_host: false,
            })
            .is_err()
    );

    done.store(true, Ordering::Relaxed);
    server.join().unwrap();
}

#[test]
fn connected_after_cancel_is_shut_down_and_rejected() {
    use std::{net::TcpStream, sync::Arc};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let connector = crate::connect::RacingConnector::default();
    let client_stream = Arc::new(TcpStream::connect(address).unwrap());
    let (mut server_stream, _) = listener.accept().unwrap();
    server_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    connector.cancel();
    assert!(connector.track(&client_stream).is_err());

    let mut byte = [0u8; 1];
    assert_eq!(server_stream.read(&mut byte).unwrap(), 0);
}

#[test]
fn cancelled_dns_lookup_returns_immediately() {
    use ureq::{
        Timeout,
        config::Config,
        http::Uri,
        unversioned::{resolver::Resolver as _, transport::NextTimeout},
    };

    let connector = crate::connect::RacingConnector::default();
    let resolver = crate::dns::CachingResolver::new(connector.clone());
    connector.cancel();
    let uri: Uri = "https://registry.npmjs.org/react/-/react-19.0.0.tgz"
        .parse()
        .unwrap();
    let err = resolver
        .resolve(
            &uri,
            &Config::default(),
            NextTimeout {
                after: Duration::from_secs(10).into(),
                reason: Timeout::Resolve,
                per_read: None,
                per_write: None,
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
}
