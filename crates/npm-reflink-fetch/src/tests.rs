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
    let client = HttpClient::new(settings());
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
