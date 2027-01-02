use super::*;

pub fn build_tgz(files: &[(&str, &[u8], u32)]) -> (Vec<u8>, Integrity) {
    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        for &(rel_path, content, mode) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(mode);
            header.set_mtime(1_700_000_000);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("package/{rel_path}"), content)
                .unwrap();
        }
        builder.finish().unwrap();
    }
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&tar_buf).unwrap();
    let tgz = gz.finish().unwrap();
    let digest: [u8; 64] = Sha512::digest(&tgz).into();
    (tgz, Integrity::from_sha512_bytes(digest))
}

pub fn write_cacache_blob(npm_cache_root: &Path, integrity: &Integrity, bytes: &[u8]) {
    let blob = content_path(&npm_cache_root.join("_cacache"), integrity);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(blob, bytes).unwrap();
}

pub fn write_sha1_cacache_blob(npm_cache_root: &Path, bytes: &[u8]) -> String {
    let sha1 = Sha1Digest(Sha1::digest(bytes).into());
    let blob = sha1_content_path(&npm_cache_root.join("_cacache"), &sha1.0);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(blob, bytes).unwrap();
    sha1.to_sri()
}

pub struct RegistryReply {
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

pub struct HttpReply {
    pub status: &'static str,
    pub content_type: Option<&'static str>,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl HttpReply {
    pub fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status: "200 OK",
            content_type: Some(content_type),
            headers: Vec::new(),
            body,
        }
    }

    pub fn status(status: &'static str) -> Self {
        Self {
            status,
            content_type: None,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

pub struct LocalTarballRegistry {
    base_url: String,
    addr: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LocalTarballRegistry {
    pub fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
        Self::start_with(|_| routes)
    }

    pub fn start_with(build_routes: impl FnOnce(&str) -> BTreeMap<String, Vec<u8>>) -> Self {
        Self::serve(|base_url| {
            let routes = build_routes(base_url);
            move |path: &str, _head: &str| {
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        })
    }

    pub fn serve<F>(build: impl FnOnce(&str) -> F) -> Self
    where
        F: Fn(&str, &str) -> Option<RegistryReply> + Send + Sync + 'static,
    {
        Self::serve_http(|base_url| {
            let respond = build(base_url);
            move |path: &str, req: &str| {
                respond(path, req).map(|reply| HttpReply {
                    status: "200 OK",
                    content_type: Some(if path.ends_with(".tgz") {
                        "application/octet-stream"
                    } else {
                        "application/json"
                    }),
                    headers: reply.headers,
                    body: reply.body,
                })
            }
        })
    }

    pub fn serve_http<F>(build: impl FnOnce(&str) -> F) -> Self
    where
        F: Fn(&str, &str) -> Option<HttpReply> + Send + Sync + 'static,
    {
        use std::{
            io::{Read as _, Write as _},
            net::TcpListener,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let respond = Arc::new(build(&base_url));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let respond = Arc::clone(&respond);
                thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    let Ok(n @ 1..) = stream.read(&mut buf) else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("");
                    if let Some(reply) = respond(path, &req) {
                        let ct = reply
                            .content_type
                            .map(|c| format!("Content-Type: {c}\r\n"))
                            .unwrap_or_default();
                        let extra: String = reply
                            .headers
                            .iter()
                            .map(|(name, value)| format!("{name}: {value}\r\n"))
                            .collect();
                        let header = format!(
                            "HTTP/1.1 {}\r\n{ct}Content-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                            reply.status,
                            reply.body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&reply.body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                });
            }
        });

        Self {
            base_url,
            addr,
            stop,
            handle: Some(handle),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

impl Drop for LocalTarballRegistry {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
