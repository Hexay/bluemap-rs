//! BlueMap 5.30's request hardening and raw-path routing (`HttpRequestInputStream`, `RoutingRequestHandler.mount`,
//! `LoggingRequestHandler`), over real sockets.

mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bm_storage::{Compression, FileStorage, ItemKey, Storage};
use bm_web::{AccessLog, LiveMap, LogSink, MapRoute, WebApp, WebOptions};
use common::{Capture, Conn, Reply, Served, get, parse};

struct Fixture {
    _dir: tempfile::TempDir,
    served: Served,
    live: Arc<LiveMap>,
    log: Capture,
}

fn app(log: &Capture) -> (tempfile::TempDir, WebApp, Arc<LiveMap>) {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir_all(web.join("assets")).unwrap();
    std::fs::write(web.join("settings.json"), b"{}").unwrap();
    let map = FileStorage::new(web.join("maps"), Compression::Gzip).map("world").unwrap();
    map.write_item(&ItemKey::Settings, b"{\"name\":\"world\"}").unwrap();
    let mut options = WebOptions::new(&web);
    let sinks: Vec<Box<dyn LogSink>> = vec![Box::new(log.clone())];
    options.access_log = AccessLog::new(r#"%2$s "%3$s %4$s %5$s" %6$s"#, sinks).unwrap();
    let mut app = WebApp::new(options).unwrap();
    let live = Arc::new(LiveMap::new(false).with_markers());
    app.add_map("world", MapRoute { storage: map, live: Some(live.clone()) }).unwrap();
    (dir, app, live)
}

fn fixture() -> Fixture {
    let log = Capture::default();
    let (dir, app, live) = app(&log);
    Fixture { _dir: dir, served: Served::start(app), live, log }
}

/// Sends `head` as is and reads until the server closes; returns the status line and the reply.
fn raw(addr: SocketAddr, head: &[u8]) -> (String, Reply) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let _ = s.write_all(head);
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let line = String::from_utf8_lossy(&buf).lines().next().unwrap_or("").to_owned();
    (line, parse(&buf, false))
}

#[test]
fn routes_on_raw_paths() {
    let f = fixture();
    let a = f.served.addr;
    let world = b"{\"name\":\"world\"}".as_slice();
    assert_eq!(get(a, "/maps/world", &[]).status, 404, "the mount itself goes to the map, not the webroot");
    assert_eq!(get(a, "//maps/world/settings.json", &[]).body, world);
    assert_eq!(get(a, "/maps/world///settings.json", &[]).body, world, "leading slashes below the mount collapse");
    f.live.set_markers("{\"live\":1}");
    assert_eq!(get(a, "/maps/wor%6Cd/live/markers.json", &[]).status, 404, "raw match: the webroot, no such file");
    assert_eq!(get(a, "/maps/world/live/markers.json", &[]).body, b"{\"live\":1}");
    assert_eq!(get(a, "/maps/world//live/markers.json", &[]).body, b"{\"live\":1}");
    assert_eq!(get(a, "/maps/world/live/markers%2Ejson", &[]).status, 404, "encoded: storage, which has none");

    let location = |t: &str| get(a, t, &[]).header("location").map(str::to_owned);
    assert_eq!(location("/assets?x=1%202&y").as_deref(), Some("/assets/?x=1%202&y"));
    assert_eq!(location("//assets?").as_deref(), Some("/assets/"));
    assert_eq!(location("/assets%2F").as_deref(), Some("/assets%2F/"), "the raw path decides");
}

#[test]
fn refuses_what_java_refuses_before_routing() {
    let f = fixture();
    let a = f.served.addr;
    let cases: [(&[u8], &str); 8] = [
        (b"GET /a|b HTTP/1.1\r\nHost: x\r\n\r\n", "400 Bad Request"),
        (b"GET /%zz HTTP/1.1\r\nHost: x\r\n\r\n", "400 Bad Request"),
        (b"GET /?a^b HTTP/1.1\r\nHost: x\r\n\r\n", "400 Bad Request"),
        (b"M-SEARCH / HTTP/1.1\r\nHost: x\r\n\r\n", "400 Bad Request"),
        (b"OPTIONS * HTTP/1.1\r\nHost: x\r\n\r\n", "400 Bad Request"),
        (b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n", "501 Not Implemented"),
        (b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0000000000000000001\r\n\r\nx", "400 Bad Request"),
        (b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 100000000\r\n\r\n", "413 Content Too Large"),
    ];
    for (head, status) in cases {
        let (line, reply) = raw(a, head);
        let label = String::from_utf8_lossy(head);
        assert_eq!(line, format!("HTTP/1.1 {status}"), "{label}");
        assert_eq!(reply.header("connection"), Some("close"), "{label}");
        assert_eq!((reply.header("server"), reply.body.len()), (None, 0), "sendErrorStatus: bare: {label}");
    }
    assert!(f.log.0.lock().unwrap().is_empty(), "never reaches the logging handler");
}

#[test]
fn malformed_heads_get_hypers_errors() {
    let f = fixture();
    let a = f.served.addr;
    let filler =
        |n: usize| format!("GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Fill: {}\r\n\r\n", "a".repeat(n));
    let fits = filler(32 * 1024 - filler(0).len());
    assert_eq!(fits.len(), 32 * 1024);
    assert_eq!(raw(a, fits.as_bytes()).1.status, 200, "a 32 KiB head is fine");
    let too_big = filler(32 * 1024 + 1 - filler(0).len());
    assert_eq!(raw(a, too_big.as_bytes()).0, "HTTP/1.1 431 Request Header Fields Too Large");
    for bad in [
        b"GET / HTTP/1.1\r\nX: a\rb\r\n\r\n".as_slice(),
        b"GET / HTTP/1.1\r\nBad Name: x\r\n\r\n",
        b"GET / HTTP/1.1\r\nno colon\r\n\r\n",
        b"GET / HTTP/1.1\r\nContent-Length: 1x\r\n\r\n",
        b"POST / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n",
    ] {
        assert_eq!(raw(a, bad).0, "HTTP/1.1 400 Bad Request", "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn access_log_lines_follow_5_30() {
    let f = fixture();
    let a = f.served.addr;
    get(a, "/settings.json?", &[("X-Forwarded-For", "a\tb, c")]);
    get(a, "//settings.json?q=%20", &[("X-Forwarded-For", "1.1.1.1"), ("X-Forwarded-For", "2.2.2.2")]);
    get(a, "/settings.json", &[("X-Forwarded-For", "\u{85}")]);
    let lines: Vec<String> = f.log.0.lock().unwrap().iter().map(|(_, l)| l.clone()).collect();
    assert_eq!(
        lines,
        [
            r#"a\tb "GET /settings.json HTTP/1.1" 200"#,
            r#"1.1.1.1 "GET /settings.json?q=%20 HTTP/1.1" 200"#,
            r#"\u0085 "GET /settings.json HTTP/1.1" 200"#,
        ]
    );
}

#[test]
fn connections_beyond_the_limit_are_closed() {
    let log = Capture::default();
    let (_dir, app, _) = app(&log);
    let served = Served::start_with_max_connections(app, 1);
    let a = served.addr;
    let mut first = Conn::open(a);
    assert_eq!(first.get("/settings.json", &[]).status, 200);
    let (_, refused) = raw(a, b"GET /settings.json HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(refused.status, 0, "closed without an answer");
    drop(first);
    let deadline = Instant::now() + Duration::from_secs(10);
    // the slot frees once the server sees the first connection close
    while get(a, "/settings.json", &[]).status != 200 {
        assert!(Instant::now() < deadline, "slot never freed");
        std::thread::sleep(Duration::from_millis(20));
    }
}
