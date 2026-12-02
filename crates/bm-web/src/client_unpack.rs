//! Client-side unpacking of packed hires tiles (docs/18). A storage that packs its hires tiles normally has the
//! server unpack and recompress each one; a client that names [`MEDIA_TYPE`] in `Accept` gets the stored model
//! body instead and unpacks it itself. The webapp is taught to by a script (`client/unpack.js`, a WASM build of
//! the unpacker inside) that the server adds to `index.html` while it serves such a storage ([`crate::client_script`]).

use bm_storage::Compression;
use http::HeaderMap;
use http::header::ACCEPT;

/// `Content-Type` of a model body, and what a client puts in `Accept` to get one.
pub(crate) const MEDIA_TYPE: &str = "application/vnd.bluemap.bmq3";
/// `Content-Type` of a model body's zstd frame sent as is, and what a client that decodes one puts in `Accept`.
pub(crate) const FRAME_MEDIA_TYPE: &str = "application/vnd.bluemap.bmq3+zstd";

/// What a request's `Accept` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
    Prbm,
    /// Model bodies (scripts before the frame decoder).
    Bodies,
    /// Model bodies, or their zstd frames as stored.
    Frames,
}

pub(crate) fn requested(headers: &HeaderMap) -> Asked {
    let types: Vec<&str> = (headers.get_all(ACCEPT).iter().filter_map(|v| v.to_str().ok()))
        .flat_map(|v| v.split(','))
        .map(|item| item.split(';').next().unwrap_or("").trim())
        .collect();
    let names = |t: &str| types.iter().any(|item| item.eq_ignore_ascii_case(t));
    if names(FRAME_MEDIA_TYPE) {
        Asked::Frames
    } else if names(MEDIA_TYPE) {
        Asked::Bodies
    } else {
        Asked::Prbm
    }
}

/// How a model-mode tile goes to a client that unpacks, which accepts `coding` (`encoding::packed_coding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// The model body in a content coding; zstd is the stored frame, others are transcoded.
    Body(Compression),
    /// The stored frame, unlabelled: the script decodes it.
    Frame,
}

impl Form {
    pub(crate) fn new(asked: Asked, coding: Compression) -> Self {
        // the browser's own zstd decoder is faster than the script's (docs/18)
        if asked == Asked::Frames && coding != Compression::Zstd { Form::Frame } else { Form::Body(coding) }
    }

    pub(crate) fn content_type(self) -> &'static str {
        if self == Form::Frame { FRAME_MEDIA_TYPE } else { MEDIA_TYPE }
    }

    /// The ETag suffix, distinct from every PRBM representation's.
    pub(crate) fn etag_suffix(self) -> &'static str {
        match self {
            Form::Body(Compression::Zstd) => "bmq3-zstd",
            Form::Body(Compression::Gzip) => "bmq3-gzip",
            Form::Body(_) => "bmq3",
            Form::Frame => "bmq3-frame",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_names_the_media_type() {
        let accept = |v: &'static str| [(ACCEPT, http::HeaderValue::from_static(v))].into_iter().collect::<HeaderMap>();
        assert_eq!(requested(&accept("Application/vnd.bluemap.BMQ3, */*")), Asked::Bodies);
        assert_eq!(requested(&accept("application/vnd.bluemap.bmq3+zstd, */*")), Asked::Frames);
        assert_eq!(requested(&accept("text/html, application/vnd.bluemap.bmq3+zstd;q=1")), Asked::Frames);
        assert_eq!(requested(&accept("application/vnd.bluemap.bmq3x")), Asked::Prbm);
        assert_eq!(requested(&accept("*/*")), Asked::Prbm);
        assert_eq!(requested(&HeaderMap::new()), Asked::Prbm);
    }
}
