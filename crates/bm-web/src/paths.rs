//! Request-target handling the way BlueMap's `HttpRequest` sees it: routing on the raw path with its leading slashes
//! collapsed, handlers on `URI.getPath()` (percent-decoded), and webroot path resolution with `Path.resolve` +
//! `normalize` + `startsWith` semantics, hardened for Windows names.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;

/// `URI.getPath()`: percent-decoded as UTF-8, malformed sequences become U+FFFD.
pub fn decode_path(raw: &str) -> Cow<'_, str> {
    percent_decode_str(raw).decode_utf8_lossy()
}

/// `HttpRequest.collapseLeadingSlashes`: `//a//b` → `/a//b`.
pub fn collapse_leading_slashes(raw: &str) -> &str {
    let slashes = raw.len() - raw.trim_start_matches('/').len();
    &raw[slashes.saturating_sub(1)..]
}

/// `RoutingRequestHandler.mount("/maps/<id>")`: the rest of `raw` below that prefix, `/` for the prefix itself.
pub fn mount_remainder<'a>(raw: &'a str, id: &str) -> Option<&'a str> {
    let rest = raw.strip_prefix("/maps/")?.strip_prefix(id)?;
    match rest {
        "" => Some("/"),
        rest if rest.starts_with('/') => Some(collapse_leading_slashes(rest)),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// Inside the root: the normalized relative path (`/`-separated, `""` = the root itself).
    Inside(String),
    /// Escapes the root (`..` past it, absolute paths): Java answers 403.
    Outside,
    /// Not a valid file name on this OS (Java: `InvalidPathException` → 404).
    Invalid,
}

const SEPARATORS: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };

/// `webRoot.resolve(rel).normalize().startsWith(webRoot)` without touching the filesystem.
pub fn resolve(rel: &str) -> Resolved {
    if rel.starts_with(SEPARATORS) || has_drive_prefix(rel) {
        return Resolved::Outside;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in rel.split(SEPARATORS) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Resolved::Outside;
                }
            }
            name if !valid_name(name) => return Resolved::Invalid,
            name => parts.push(name),
        }
    }
    Resolved::Inside(parts.join("/"))
}

fn has_drive_prefix(rel: &str) -> bool {
    cfg!(windows) && rel.as_bytes().get(1) == Some(&b':')
}

#[cfg(windows)]
fn valid_name(name: &str) -> bool {
    const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    // Win32 silently strips trailing dots/spaces and maps device names anywhere: refuse both
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = RESERVED.contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    !device
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
}

#[cfg(not(windows))]
fn valid_name(name: &str) -> bool {
    !name.contains('\0')
}

/// `rel` as Java's `Path.resolve` keeps it before `normalize`: empty segments dropped, `.`/`..` kept.
pub fn unnormalized(rel: &str) -> String {
    rel.split(SEPARATORS).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/")
}

/// `root` joined with a `/`-separated relative path using the OS separator.
pub fn join(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    rel.split('/').filter(|s| !s.is_empty()).for_each(|s| p.push(s));
    p
}

/// `Path.hashCode()`: `WindowsPath` hashes the upper-cased string, `UnixPath` the bytes.
pub fn java_path_hash(path: &Path) -> i32 {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        s.encode_utf16().fold(0i32, |h, c| {
            let up = char::from_u32(c.into()).map_or(c, |ch| ch.to_uppercase().next().map_or(c, |u| u as u16));
            h.wrapping_mul(31).wrapping_add(up.into())
        })
    } else {
        s.bytes().fold(0i32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()))
    }
}
