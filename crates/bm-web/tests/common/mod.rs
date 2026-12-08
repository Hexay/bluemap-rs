//! A raw HTTP/1.1 client (exact targets, visible framing) and an in-process server runner.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bm_web::{Level, LogSink, WebApp, WebServer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Body after de-chunking; still content-encoded.
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Body with `Content-Encoding` undone (gzip, and the zstd we send for packed hires tiles).
    pub fn decoded(&self) -> Vec<u8> {
        match self.header("content-encoding") {
            Some("gzip") => gunzip(&self.body),
            Some("zstd") => bm_compress::Compression::Zstd.decompress(&self.body, 1 << 30).expect("valid zstd"),
            Some(other) => panic!("unexpected content-encoding {other}"),
            None => self.body.clone(),
        }
    }
}

pub fn gunzip(data: &[u8]) -> Vec<u8> {
    bm_compress::Compression::Gzip.decompress(data, 1 << 30).expect("valid gzip")
}

pub fn get(addr: SocketAddr, target: &str, headers: &[(&str, &str)]) -> Reply {
    request(addr, "GET", target, headers)
}

pub fn request(addr: SocketAddr, method: &str, target: &str, headers: &[(&str, &str)]) -> Reply {
    let mut s = connect(addr);
    send(&mut s, addr, method, target, &[&[("Connection", "close")], headers].concat());
    let raw = read_response(&mut s, method == "HEAD");
    parse(&raw, method == "HEAD")
}

/// A keep-alive connection, one `GET` at a time (a flood without a TCP handshake per request).
pub struct Conn(TcpStream, SocketAddr);

impl Conn {
    pub fn open(addr: SocketAddr) -> Self {
        Self(connect(addr), addr)
    }

    /// Reconnects first if the server closed the connection.
    pub fn get(&mut self, target: &str, headers: &[(&str, &str)]) -> Reply {
        send(&mut self.0, self.1, "GET", target, headers);
        let reply = parse(&read_response(&mut self.0, false), false);
        if reply.header("connection").is_some_and(|v| v.eq_ignore_ascii_case("close")) || reply.status == 0 {
            self.0 = connect(self.1);
        }
        reply
    }
}

fn connect(addr: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s
}

fn send(s: &mut TcpStream, addr: SocketAddr, method: &str, target: &str, headers: &[(&str, &str)]) {
    let mut req = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
}

/// Reads one response by its framing: Java ignores `Connection: close`, so EOF never comes.
fn read_response(s: &mut TcpStream, head: bool) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let mut fill = |raw: &mut Vec<u8>| match s.read(&mut chunk) {
        Ok(0) | Err(_) => false,
        Ok(n) => {
            raw.extend_from_slice(&chunk[..n]);
            true
        }
    };
    let split = loop {
        if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if !fill(&mut raw) {
            return raw;
        }
    };
    let reply = parse(&raw, true);
    if head || matches!(reply.status, 100..=199 | 204 | 304) {
        return raw;
    }
    let chunked = reply.header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    let length = reply.header("content-length").and_then(|v| v.parse::<usize>().ok());
    loop {
        let body = &raw[split..];
        let done = if chunked {
            body.ends_with(b"0\r\n\r\n") && dechunk_complete(body)
        } else {
            length.is_some_and(|l| body.len() >= l)
        };
        if done || !fill(&mut raw) {
            return raw;
        }
    }
}

fn dechunk_complete(mut data: &[u8]) -> bool {
    loop {
        let Some(eol) = data.windows(2).position(|w| w == b"\r\n") else { return false };
        let Ok(size) = usize::from_str_radix(String::from_utf8_lossy(&data[..eol]).trim(), 16) else { return false };
        if size == 0 {
            return true;
        }
        if data.len() < eol + 2 + size + 2 {
            return false;
        }
        data = &data[eol + 2 + size + 2..];
    }
}

pub fn parse(raw: &[u8], head: bool) -> Reply {
    // status 0 = the server closed the connection without answering
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Reply { status: 0, headers: Vec::new(), body: Vec::new() };
    };
    let head_text = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head_text.split("\r\n");
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).collect();
    let mut reply = Reply { status, headers, body: Vec::new() };
    let rest = &raw[split + 4..];
    reply.body = if head {
        Vec::new()
    } else if reply.header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        dechunk(rest)
    } else {
        rest.to_vec()
    };
    reply
}

/// Chunked transfer decoding; stops at the terminating or at an incomplete chunk.
pub fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(eol) = data.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&data[..eol]).trim(), 16).unwrap_or(0);
        if size == 0 || data.len() < eol + 2 + size + 2 {
            break;
        }
        out.extend_from_slice(&data[eol + 2..eol + 2 + size]);
        data = &data[eol + 2 + size + 2..];
    }
    out
}

/// A server on its own runtime and thread; stopped (gracefully) on drop.
pub struct Served {
    pub addr: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Served {
    pub fn start(app: WebApp) -> Self {
        Self::start_with_blocking_threads(app, 512)
    }

    /// With a blocking pool of `threads` (tokio's default is 512).
    pub fn start_with_blocking_threads(app: WebApp, threads: usize) -> Self {
        Self::spawn(app, threads, 5000)
    }

    pub fn start_with_max_connections(app: WebApp, connections: usize) -> Self {
        Self::spawn(app, 512, connections)
    }

    fn spawn(app: WebApp, threads: usize, connections: usize) -> Self {
        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let (stop, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt =
                tokio::runtime::Builder::new_multi_thread().max_blocking_threads(threads).enable_all().build().unwrap();
            rt.block_on(async move {
                let server = WebServer::bind("127.0.0.1", 0).await.unwrap().with_max_connections(connections);
                addr_tx.send(server.local_addr()).unwrap();
                server
                    .serve(app, async {
                        let _ = stop_rx.await;
                    })
                    .await
                    .unwrap();
            });
        });
        Self { addr: addr_rx.recv().unwrap(), stop: Some(stop), thread: Some(thread) }
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What scripts before the frame decoder ask for.
pub const UNPACKS: (&str, &str) = ("Accept", "application/vnd.bluemap.bmq3, */*");
/// What the current script asks for (`client/unpack.js`).
pub const UNPACKS_FRAMES: (&str, &str) =
    ("Accept", "application/vnd.bluemap.bmq3+zstd, application/vnd.bluemap.bmq3, */*");
pub const PRBM_TYPE: Option<&str> = Some("application/octet-stream");
pub const TILE: &str = "/maps/world/tiles/0/x0/z0.prbm";
pub const RAW_TILE: &str = "/maps/world/tiles/0/x1/z0.prbm";

/// A tile model with `quads` distinct quads, as PRBM.
pub fn prbm_of(quads: u32) -> Vec<u8> {
    let mut m = bm_format::prbm::TileModel::default();
    for q in 0..quads {
        let (x, z) = ((q % 8) as f32, (q / 8) as f32);
        for tri in [
            [[x, 64., z], [x, 64., z + 1.], [x + 1., 64., z + 1.]],
            [[x, 64., z], [x + 1., 64., z + 1.], [x + 1., 64., z]],
        ] {
            tri.iter().for_each(|p| m.position.extend(p));
            m.color.extend([0.5, 0.5, 1.]);
            m.sunlight.push(15);
            m.blocklight.push(2);
            m.material.push(q / 10);
        }
        m.uv.extend([0., 0., 0., 1., 1., 1., 0., 0., 1., 1., 1., 0.]);
        m.ao.extend([1., 1., 0.5, 1., 0.5, 0.75]);
    }
    let mut out = Vec::new();
    m.write_prbm(&mut out).unwrap();
    out
}

pub fn prbm() -> Vec<u8> {
    prbm_of(40)
}

/// Map `world` with [`TILE`], which the model holds, and [`RAW_TILE`], which it stores raw.
pub fn packing_map(root: &std::path::Path, format: bm_storage::Format) -> Arc<dyn bm_storage::MapStorage> {
    use bm_storage::{Compression, FileStorage, GridKey, Storage};
    let map = FileStorage::open(root.join("maps"), Compression::Gzip, format, false).unwrap().map("world").unwrap();
    map.write_grid(GridKey::Hires, (0, 0), &prbm()).unwrap();
    map.write_grid(GridKey::Hires, (1, 0), b"not a PRBM").unwrap();
    map
}

/// Collects access-log lines.
#[derive(Clone, Default)]
pub struct Capture(pub Arc<Mutex<Vec<(Level, String)>>>);

impl LogSink for Capture {
    fn log(&self, level: Level, message: &str) {
        self.0.lock().unwrap().push((level, message.to_owned()));
    }
}
