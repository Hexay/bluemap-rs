//! `LoggingRequestHandler`: one line per request in the configured Java format, 5xx as warnings. Args: 1 source ip,
//! 2 leftmost `X-Forwarded-For` (else the source), 3 method, 4 `path?query`, 5 version, 6 status code, 7 reason;
//! 2-5 with control characters escaped.

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};

use crate::WebError;
use crate::javafmt::{Arg, JavaFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARNING",
        }
    }
}

pub trait LogSink: Send + Sync {
    fn log(&self, level: Level, message: &str);
}

/// What the log line needs from a request, captured before routing rewrites anything.
#[derive(Debug, Clone)]
pub struct RequestInfo<'a> {
    pub source: IpAddr,
    /// [`forwarded_for`] of the request headers.
    pub forwarded_for: Option<String>,
    pub method: &'a str,
    /// Raw (still percent-encoded) with leading slashes collapsed; logged as `path?query`, without `?` for an empty
    /// query.
    pub path: &'a str,
    /// Raw.
    pub query: &'a str,
    pub version: &'static str,
}

/// `LoggingRequestHandler`'s `X-Forwarded-For`: the first comma-separated value of all its lines joined.
pub fn forwarded_for(headers: &http::HeaderMap) -> Option<String> {
    let joined = crate::request_check::joined(headers, http::header::HeaderName::from_static("x-forwarded-for"))?;
    // Java's `split` drops trailing empty strings, so only all-empty segments leave no value
    if joined.split(',').all(str::is_empty) {
        return None;
    }
    Some(joined.split(',').next().unwrap_or("").trim_matches(|c: char| c <= ' ').to_owned())
}

/// `LoggingRequestHandler.escapeControlCharacters`.
pub fn escape_control_chars(s: &str) -> Cow<'_, str> {
    if !s.chars().any(char::is_control) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

pub struct AccessLog {
    format: JavaFormat,
    sinks: Vec<Box<dyn LogSink>>,
}

impl AccessLog {
    pub fn new(format: &str, sinks: Vec<Box<dyn LogSink>>) -> Result<Self, WebError> {
        let format = JavaFormat::compile(format)?;
        if format.max_arg() > 7 {
            return Err(WebError::LogFormatArgs(format.max_arg()));
        }
        Ok(Self { format, sinks })
    }

    pub fn disabled() -> Self {
        Self { format: JavaFormat::compile("").expect("empty pattern"), sinks: Vec::new() }
    }

    pub fn is_enabled(&self) -> bool {
        !self.sinks.is_empty()
    }

    pub fn log(&self, req: &RequestInfo<'_>, status: u16, reason: &str) {
        if self.sinks.is_empty() {
            return;
        }
        let source = java_host_address(req.source);
        let xff = req.forwarded_for.as_deref().unwrap_or(&source);
        let address = if req.query.is_empty() { req.path.to_owned() } else { format!("{}?{}", req.path, req.query) };
        let line = self.format.format(&[
            Arg::Str(source.as_str().into()),
            Arg::Str(escape_control_chars(xff)),
            Arg::Str(escape_control_chars(req.method)),
            Arg::Str(escape_control_chars(&address)),
            Arg::Str(escape_control_chars(req.version)),
            Arg::Int(status.into()),
            Arg::Str(reason.into()),
        ]);
        let level = if status < 500 { Level::Info } else { Level::Warning };
        self.sinks.iter().for_each(|s| s.log(level, &line));
    }
}

/// `InetAddress.getHostAddress`: IPv4-mapped addresses as IPv4, IPv6 uncompressed (`0:0:0:0:0:0:0:1`).
pub fn java_host_address(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => v6.segments().iter().map(|s| format!("{s:x}")).collect::<Vec<_>>().join(":"),
        },
    }
}

/// `Logger.file` with BlueMap's `LogFormatter`: `[yyyy-MM-dd HH:mm:ss][LEVEL] msg`. Writes on a background thread
/// so requests never wait on disk (the timestamp is formatted there too); flushes whenever the queue runs dry.
pub struct FileSink {
    tx: Sender<Line>,
}

struct Line {
    at: SystemTime,
    level: Level,
    message: String,
}

impl FileSink {
    /// `file_pattern` is `String.format`ted with the current local time as argument 1, like BlueMap does.
    pub fn open(file_pattern: &str, append: bool) -> Result<Self, WebError> {
        let name = JavaFormat::compile(file_pattern)?.format(&[Arg::Time(Local::now())]);
        let path = PathBuf::from(name);
        let io_err = |source| WebError::LogFile { path: path.clone(), source };
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(io_err)?;
        }
        let file =
            OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(&path).map_err(io_err)?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("bm-web-log".into())
            .spawn(move || write_loop(BufWriter::new(file), rx))
            .map_err(io_err)?;
        Ok(Self { tx })
    }
}

fn write_loop(mut out: BufWriter<File>, rx: mpsc::Receiver<Line>) {
    // local-time conversion is slow on Windows: once per second of log time
    let mut stamp = (u64::MAX, String::new());
    let mut write = |out: &mut BufWriter<File>, line: Line| {
        let secs = line.at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if secs != stamp.0 {
            let local = i64::try_from(secs).ok().and_then(|s| Local.timestamp_opt(s, 0).single());
            stamp = (secs, local.map_or_else(String::new, |t| t.format("%Y-%m-%d %H:%M:%S").to_string()));
        }
        let _ = write!(out, "[{}][{}] {}{LINE_SEP}", stamp.1, line.level.name(), line.message);
    };
    while let Ok(line) = rx.recv() {
        write(&mut out, line);
        while let Ok(more) = rx.try_recv() {
            write(&mut out, more);
        }
        let _ = out.flush();
    }
}

const LINE_SEP: &str = if cfg!(windows) { "\r\n" } else { "\n" };

impl LogSink for FileSink {
    fn log(&self, level: Level, message: &str) {
        let _ = self.tx.send(Line { at: SystemTime::now(), level, message: message.to_owned() });
    }
}

/// BlueMap's `-b` verbose console logger: `[HH:mm:ss LEVEL] msg`.
pub struct StdoutSink;

impl LogSink for StdoutSink {
    fn log(&self, level: Level, message: &str) {
        println!("[{} {}] {message}", Local::now().format("%H:%M:%S"), level.name());
    }
}
