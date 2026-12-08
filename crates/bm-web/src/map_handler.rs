//! `/maps/<id>…`: `MapRequestHandler` (live routes, exact raw paths) in front of `MapStorageRequestHandler` (tiles and
//! items, on the decoded path).

use std::net::IpAddr;
use std::sync::Arc;

use axum::body::Body;
use bm_config::IpCidr;
use bm_storage::{GridKey, ItemKey, MapStorage};
use http::header::{CONTENT_ENCODING, CONTENT_TYPE, ETAG, RETRY_AFTER, VARY};
use http::{HeaderMap, HeaderValue, Method, Response, StatusCode};
use tokio_util::sync::CancellationToken;

use crate::client_key::ClientKey;
use crate::encoding::Accepted;
use crate::live::{LiveBody, LiveMap};
use crate::map_data::{self, Reply, ServerUnpackPolicy, Target};
use crate::paths::decode_path;
use crate::response::{empty, header_static};
use crate::validators::IfNoneMatch;
use crate::{client_unpack, content_type, tile_versions};

/// One served map: its storage and, when the app provides live data, its [`LiveMap`].
#[derive(Clone)]
pub struct MapRoute {
    pub storage: Arc<dyn MapStorage>,
    pub live: Option<Arc<LiveMap>>,
}

/// How map data is served, from [`crate::WebOptions`].
pub(crate) struct Serving {
    pub etags: bool,
    pub client_unpack: bool,
    pub server_unpack: Arc<ServerUnpackPolicy>,
    pub trusted_proxies: Vec<IpCidr>,
}

const NO_STORE: [&str; 4] = ["Cache-Control", "Cloudflare-CDN-Cache-Control", "CDN-Cache-Control", "Surrogate-Control"];
const NOT_ACCEPTABLE: &str = "406 Not Acceptable: this map's tiles are only sent to the bluemap-rs webapp (its \
                              index.html loads the script that unpacks them), see server-unpack in webserver.conf\n";

/// `raw`: the raw path below the map's mount (`/` for the mount itself), leading slashes collapsed.
pub(crate) async fn handle(
    route: &MapRoute,
    raw: &str,
    method: &Method,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    serving: &Serving,
    shutdown: &CancellationToken,
) -> Response<Body> {
    if let Some(live) = &route.live {
        match raw {
            "/live/players.json" if let Some(body) = live.players() => {
                return live_json(body, method, headers, serving.etags);
            }
            "/live/markers.json" if let Some(body) = live.markers() => {
                return live_json(body, method, headers, serving.etags);
            }
            "/live/sse" if live.sse_enabled() => return sse(live, shutdown.clone()),
            _ => {}
        }
    }
    let path = decode_path(raw);
    if let Some(specs) = path.strip_prefix("/tile-versions/") {
        return tile_versions(route, specs, serving).await;
    }
    storage(route, &path, method, headers, peer, serving).await
}

/// Only for the client script: a map without it answers as if the route did not exist.
async fn tile_versions(route: &MapRoute, specs: &str, serving: &Serving) -> Response<Body> {
    if !(serving.client_unpack && serving.etags && route.storage.packs_hires()) {
        return empty(StatusCode::NOT_FOUND);
    }
    let Some(rects) = tile_versions::parse(specs) else { return empty(StatusCode::BAD_REQUEST) };
    let storage = route.storage.clone();
    match tokio::task::spawn_blocking(move || tile_versions::body(storage.as_ref(), &rects)).await {
        Ok(Ok(body)) => {
            let mut res = Response::new(Body::from(body));
            header_static(&mut res, CONTENT_TYPE, "text/plain; charset=utf-8");
            no_store(&mut res);
            res
        }
        Ok(Err(e)) => {
            tracing::error!("Failed to read tile versions for web-request: {e}");
            empty(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Err(e) => {
            tracing::error!("tile versions read panicked: {e}");
            empty(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// The body as Java sends it; with `etags`, plus its ETag and a 304 for a client that already holds it.
fn live_json(live: Option<LiveBody>, method: &Method, headers: &HeaderMap, etags: bool) -> Response<Body> {
    let (body, etag) = match live {
        Some(LiveBody { body, etag }) if etags => {
            if IfNoneMatch::from_request(method, headers).is_some_and(|inm| inm.matches(&etag)) {
                let mut res = empty(StatusCode::NOT_MODIFIED);
                res.headers_mut().insert(ETAG, etag);
                no_store(&mut res);
                return res;
            }
            (Body::from(body), Some(etag))
        }
        Some(LiveBody { body, .. }) => (Body::from(body), None),
        None => (Body::empty(), None),
    };
    let mut res = Response::new(body);
    header_static(&mut res, CONTENT_TYPE, "application/json");
    if let Some(etag) = etag {
        res.headers_mut().insert(ETAG, etag);
    }
    no_store(&mut res);
    res
}

fn sse(live: &Arc<LiveMap>, shutdown: CancellationToken) -> Response<Body> {
    let Some(stream) = live.subscribe(shutdown) else { return empty(StatusCode::NOT_FOUND) };
    let mut res = Response::new(Body::from_stream(stream));
    header_static(&mut res, CONTENT_TYPE, "text/event-stream");
    no_store(&mut res);
    res.headers_mut().insert("X-Accel-Buffering", HeaderValue::from_static("no"));
    res
}

fn no_store(res: &mut Response<Body>) {
    for name in NO_STORE {
        res.headers_mut().insert(name, HeaderValue::from_static("no-store"));
    }
}

/// A refusal that depends on `Accept` and must not be cached as the tile.
fn refused(status: StatusCode, body: &'static str) -> Response<Body> {
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = status;
    no_store(&mut res);
    header_static(&mut res, VARY, "Accept, Accept-Encoding");
    res
}

async fn storage(
    route: &MapRoute,
    path: &str,
    method: &Method,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    serving: &Serving,
) -> Response<Body> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let (path, gz_url) = match path.strip_suffix(".gz") {
        Some(p) => (p, true),
        None => (path, false),
    };
    let target = match parse_tile(path) {
        Some(Ok((lod, x, z))) => Target::Tile(if lod == 0 { GridKey::Hires } else { GridKey::Lowres(lod) }, (x, z)),
        Some(Err(())) => return empty(StatusCode::NOT_FOUND),
        None => match item_key(path) {
            Some(item) => Target::Item(item),
            None => return empty(StatusCode::NOT_FOUND),
        },
    };
    let content_type = match &target {
        Target::Tile(GridKey::Hires, _) => content_type::OCTET_STREAM,
        Target::Tile(..) => "image/png",
        Target::Item(_) => content_type::map_item(path),
    };
    let is_tile = matches!(target, Target::Tile(..));
    let req = map_data::Request {
        target,
        is_png: content_type == "image/png",
        gz_url,
        accepted: Accepted::from_headers(headers),
        if_none_match: IfNoneMatch::from_request(method, headers),
        etags: serving.etags,
        unpacks: serving.client_unpack.then(|| client_unpack::requested(headers)),
        server_unpack: serving.server_unpack.clone(),
        client: ClientKey::of(peer, headers, &serving.trusted_proxies),
    };
    let storage = route.storage.clone();
    match tokio::task::spawn_blocking(move || map_data::serve(storage.as_ref(), req)).await {
        Ok(Ok(Reply::NotModified(etag))) => {
            let mut res = empty(StatusCode::NOT_MODIFIED);
            res.headers_mut().insert(ETAG, etag);
            res
        }
        Ok(Ok(Reply::Found { encoded, etag, negotiated })) => {
            let mut res = Response::new(Body::from(encoded.body));
            header_static(&mut res, CONTENT_TYPE, negotiated.unwrap_or(content_type));
            if let Some(coding) = encoded.content_encoding {
                header_static(&mut res, CONTENT_ENCODING, coding);
            }
            let has_etag = etag.is_some();
            if let Some(etag) = etag {
                res.headers_mut().insert(ETAG, etag);
            }
            // a cache must not hand a packed body to a client that did not ask for one
            if negotiated.is_some() && !gz_url {
                header_static(&mut res, VARY, "Accept, Accept-Encoding");
            } else if has_etag && !gz_url {
                header_static(&mut res, VARY, "Accept-Encoding");
            }
            res
        }
        Ok(Ok(Reply::Busy)) => {
            // empty: `finish` writes the usual error body
            let mut res = refused(StatusCode::SERVICE_UNAVAILABLE, "");
            header_static(&mut res, RETRY_AFTER, "1");
            res
        }
        Ok(Ok(Reply::NotAcceptable)) => {
            let mut res = refused(StatusCode::NOT_ACCEPTABLE, NOT_ACCEPTABLE);
            header_static(&mut res, CONTENT_TYPE, "text/plain; charset=utf-8");
            res
        }
        Ok(Ok(Reply::Missing)) if is_tile => empty(StatusCode::NO_CONTENT),
        Ok(Ok(Reply::Missing)) => empty(StatusCode::NOT_FOUND),
        Ok(Err(e)) => {
            tracing::error!("Failed to read map-tile for web-request: {e}");
            empty(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Err(e) => {
            tracing::error!("map storage read panicked: {e}");
            empty(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

fn item_key(path: &str) -> Option<ItemKey> {
    Some(match path {
        "settings.json" => ItemKey::Settings,
        "textures.json" => ItemKey::Textures,
        "live/markers.json" => ItemKey::Markers,
        "live/players.json" => ItemKey::Players,
        _ => ItemKey::asset(path.strip_prefix("assets/")?),
    })
}

/// `tiles/([\d/]+)/x(-?[\d/]+)z(-?[\d/]+).*` (full match). `None` = no match; `Some(Err)` = matched but the
/// numbers don't parse (Java's `NumberFormatException` → 404).
pub(crate) fn parse_tile(path: &str) -> Option<Result<(u32, i32, i32), ()>> {
    let rest = path.strip_prefix("tiles/")?;
    // 'x' is outside [\d/], so group 1 is the whole digit/slash run minus the '/' before 'x'
    let (run, rest) = split_run(rest, 0);
    let lod = run.strip_suffix('/').filter(|l| !l.is_empty())?;
    let (x, rest) = split_run(rest.strip_prefix('x')?, 1);
    let (z, tail) = split_run(rest.strip_prefix('z')?, 1);
    let line_break = ['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'];
    if x.trim_start_matches('-').is_empty() || z.trim_start_matches('-').is_empty() || tail.contains(line_break) {
        return None;
    }
    let int = |s: &str| s.replace('/', "").parse::<i32>().map_err(|_| ());
    Some(lod.parse::<i32>().map_err(|_| ()).and_then(|lod| Ok((lod.unsigned_abs(), int(x)?, int(z)?))))
}

/// Splits off `-?[\d/]*` (the sign only when `signed` is 1).
fn split_run(s: &str, signed: usize) -> (&str, &str) {
    let start = if s.starts_with('-') { signed } else { 0 };
    let run = s[start..].len() - s[start..].trim_start_matches(|c: char| c.is_ascii_digit() || c == '/').len();
    s.split_at(start + run)
}
