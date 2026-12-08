//! Scripts the server adds to the webapp's `index.html`: the unpacker (`client/unpack.js`, docs/18) while a served
//! map packs its hires tiles, and the height fix (`client/height.js`, docs/26) always. Each is named by a hash of
//! its body, so a new build is a new URL.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, LazyLock};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::static_cache::FileEntry;

const WASM_PLACEHOLDER: &str = "__UNPACK_WASM_BASE64__";
/// `unpack.js` is one scope; what grew out of it stays in files of its own.
const PARTS_PLACEHOLDER: &str = "// __CLIENT_PARTS__";
const PARTS: &str = concat!(
    include_str!("../client/prefetch.js"),
    include_str!("../client/revalidate.js"),
    include_str!("../client/slots.js"),
    include_str!("../client/marker_batch.js"),
    include_str!("../client/markers.js"),
    include_str!("../client/marker_poll.js")
);

pub(crate) struct Script {
    /// In the file name; an `index.html` that already mentions it is left alone.
    stem: &'static str,
    /// Relative to the webroot.
    pub path: String,
    /// Of the body, 8 hex digits.
    pub hash: String,
    pub file: Arc<FileEntry>,
}

impl Script {
    fn new(stem: &'static str, body: String) -> Self {
        let mut hasher = DefaultHasher::new();
        body.hash(&mut hasher);
        let hash = format!("{:08x}", hasher.finish() as u32);
        let file = FileEntry::generated(body.into());
        Self { stem, path: format!("assets/{stem}-{hash}.js"), hash, file }
    }

    /// This script's path under any build's hash: an `index.html` cached before an upgrade still names the old one.
    pub(crate) fn serves(&self, rel: &str) -> bool {
        let hash =
            rel.strip_prefix("assets/").and_then(|r| r.strip_prefix(self.stem)).and_then(|r| r.strip_prefix('-'));
        hash.and_then(|h| h.strip_suffix(".js"))
            .is_some_and(|h| h.len() == 8 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    fn tag(&self) -> String {
        format!("<script src=\"./{}\" defer></script>", self.path)
    }
}

pub(crate) static UNPACK: LazyLock<Script> = LazyLock::new(|| {
    let wasm = STANDARD.encode(include_bytes!("../client/unpack.wasm"));
    let body = include_str!("../client/unpack.js").replace(PARTS_PLACEHOLDER, PARTS).replace(WASM_PLACEHOLDER, &wasm);
    Script::new("bluemap-rs-unpack", body)
});

const HEIGHT_LOWRES_PLACEHOLDER: &str = "// __HEIGHT_LOWRES__";

pub(crate) static HEIGHT: LazyLock<Script> = LazyLock::new(|| {
    let body = include_str!("../client/height.js")
        .replace(HEIGHT_LOWRES_PLACEHOLDER, include_str!("../client/height_lowres.js"));
    Script::new("bluemap-rs-height", body)
});

/// Which scripts a site's `index.html` loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scripts {
    None,
    Height,
    All,
}

impl Scripts {
    /// `enabled`: the `client-unpack` server option; `packs`: a served map packs its hires tiles.
    pub(crate) fn for_site(enabled: bool, packs: bool) -> Self {
        match (enabled, packs) {
            (false, _) => Self::None,
            (true, false) => Self::Height,
            (true, true) => Self::All,
        }
    }

    pub(crate) fn list(self) -> &'static [&'static LazyLock<Script>] {
        static HEIGHT_ONLY: [&LazyLock<Script>; 1] = [&HEIGHT];
        static ALL: [&LazyLock<Script>; 2] = [&UNPACK, &HEIGHT];
        match self {
            Self::None => &[],
            Self::Height => &HEIGHT_ONLY,
            Self::All => &ALL,
        }
    }

    /// Of every script's body: in the scripted `index.html`'s ETag, so an upgrade reaches viewers.
    pub(crate) fn hash(self) -> String {
        self.list().iter().map(|s| s.hash.as_str()).collect::<Vec<_>>().join("-")
    }

    pub(crate) fn serving(self, rel: &str) -> Option<&'static Script> {
        self.list().iter().map(|s| &***s).find(|s| s.serves(rel))
    }

    /// `index_html` with these scripts loaded ahead of the webapp's own; `None` if there is nothing to add them in
    /// front of or they are all there already. `defer`: they download alongside the webapp's module script instead
    /// of holding up the parser for a round trip, and deferred and module scripts run in document order, ours first.
    pub(crate) fn add_to(self, index_html: &[u8]) -> Option<Vec<u8>> {
        let html = std::str::from_utf8(index_html).ok()?;
        let at = html.find("<script")?;
        let tags: Vec<String> = self.list().iter().filter(|s| !html.contains(s.stem)).map(|s| s.tag()).collect();
        if tags.is_empty() {
            return None;
        }
        Some(format!("{}{}\n      {}", &html[..at], tags.join("\n      "), &html[at..]).into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_go_in_front_of_the_webapp_once() {
        let html = b"<head><title>x</title>\n<script type=\"module\" src=\"./assets/index.js\"></script></head>";
        let made = String::from_utf8(Scripts::All.add_to(html).unwrap()).unwrap();
        let (unpack, height) = (UNPACK.tag(), HEIGHT.tag());
        assert!(made.find(&unpack).unwrap() < made.find(&height).unwrap());
        assert!(made.find(&height).unwrap() < made.find("type=\"module\"").unwrap());
        let stripped = made.replace(&format!("{unpack}\n      {height}\n      "), "");
        assert_eq!(stripped, String::from_utf8_lossy(html));
        assert_eq!(Scripts::All.add_to(made.as_bytes()), None);
        assert_eq!(Scripts::All.add_to(b"<html></html>"), None);
        assert_eq!(Scripts::None.add_to(html), None);
        let height_only = String::from_utf8(Scripts::Height.add_to(html).unwrap()).unwrap();
        assert!(height_only.contains(&height) && !height_only.contains("bluemap-rs-unpack"));
        let crate::static_cache::Content::Memory(body) = &UNPACK.file.content else { panic!("generated in memory") };
        assert!(!String::from_utf8_lossy(body).contains(WASM_PLACEHOLDER));
        let crate::static_cache::Content::Memory(body) = &HEIGHT.file.content else { panic!("generated in memory") };
        let body = String::from_utf8_lossy(body);
        assert!(!body.contains(HEIGHT_LOWRES_PLACEHOLDER) && body.contains("function patchLowres"));
    }

    #[test]
    fn script_paths_of_any_build() {
        assert!(UNPACK.serves(&UNPACK.path) && HEIGHT.serves(&HEIGHT.path));
        assert!(UNPACK.serves("assets/bluemap-rs-unpack-0123abcd.js"));
        assert!(!HEIGHT.serves("assets/bluemap-rs-unpack-0123abcd.js"));
        for other in [
            "assets/bluemap-rs-unpack-0123abc.js",
            "assets/bluemap-rs-unpack-0123abcg.js",
            "bluemap-rs-unpack-0123abcd.js",
            "assets/bluemap-rs-unpack-0123abcd.js.map",
        ] {
            assert!(!UNPACK.serves(other), "{other}");
        }
        assert_eq!(Scripts::Height.serving(&UNPACK.path).map(|s| s.stem), None);
        assert_eq!(Scripts::All.serving(&HEIGHT.path).map(|s| s.stem), Some(HEIGHT.stem));
    }
}
