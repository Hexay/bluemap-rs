//! The bundled BlueMap webapp (see `NOTICE`) and the webroot setup BlueMap does on start
//! (`BlueMapService.createOrUpdateWebApp`, `WebFilesManager`).

use std::borrow::Cow;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use bm_map::settings::{WebappConfig, WebappSettings};
use bytes::Bytes;
use rust_embed::RustEmbed;

use crate::WebError;
use crate::paths::join;

/// BlueMap release the embedded webapp (and our `Server` header) comes from.
pub use bm_config::generate::BLUEMAP_VERSION as WEBAPP_VERSION;

#[derive(RustEmbed)]
#[folder = "webapp/"]
struct Webapp;

pub(crate) struct EmbeddedFile {
    pub data: Bytes,
    pub last_modified_ms: i64,
}

/// A bundled file by `/`-separated path relative to the webroot.
pub(crate) fn embedded_file(rel: &str) -> Option<EmbeddedFile> {
    let file = Webapp::get(rel)?;
    let data = match file.data {
        Cow::Borrowed(b) => Bytes::from_static(b),
        Cow::Owned(v) => Bytes::from(v),
    };
    let secs = file.metadata.last_modified().unwrap_or(0);
    Some(EmbeddedFile { data, last_modified_ms: i64::try_from(secs).unwrap_or(0) * 1000 })
}

pub(crate) fn embedded_is_dir(rel: &str) -> bool {
    rel.is_empty() || Webapp::iter().any(|f| f.strip_prefix(rel).is_some_and(|r| r.starts_with('/')))
}

/// Paths of all bundled files.
pub fn webapp_files() -> impl Iterator<Item = Cow<'static, str>> {
    Webapp::iter()
}

/// What [`install_webapp`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebappInstall {
    Kept,
    Installed,
    /// The old `index.html` did not load the bundled webapp; it was moved to `backup` first.
    Replaced {
        backup: PathBuf,
    },
}

/// The bundled `index.html`'s entry script, e.g. `assets/index-CiYMyZas.js` (Vite puts a content hash in the name).
static BUNDLED_ENTRY: LazyLock<String> = LazyLock::new(|| {
    let html = Webapp::get("index.html").expect("bundled index.html");
    let html = String::from_utf8_lossy(&html.data);
    let src = html.split("src=\"").nth(1).and_then(|s| s.split('"').next()).expect("index.html has a script src");
    src.trim_start_matches("./").to_owned()
});

/// `filesNeedUpdate` + `updateFiles`: when `force`, `index.html` is missing, or it does not load the bundled
/// entry script, writes every bundled file into `webroot`, replacing same-named files. Everything else (root
/// `settings.json`, custom scripts/styles, `maps/`) is left alone.
///
/// Beyond upstream (docs/15): a stale `index.html` (an older BlueMap's, which upstream keeps until the user deletes
/// it) is moved to `index.html.bak[.N]` and replaced; one that still loads the bundled script keeps user edits.
pub fn install_webapp(webroot: &Path, force: bool) -> Result<WebappInstall, WebError> {
    let index = webroot.join("index.html");
    let stale = match std::fs::read(&index) {
        Ok(html) => !String::from_utf8_lossy(&html).contains(BUNDLED_ENTRY.as_str()),
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(WebError::Io { op: "read", path: index, source: e }),
    };
    let present = index.is_file();
    if present && !stale && !force {
        return Ok(WebappInstall::Kept);
    }
    let backup = if stale { Some(back_up(&index)?) } else { None };
    write_bundled(webroot)?;
    Ok(match backup {
        Some(backup) => WebappInstall::Replaced { backup },
        None => WebappInstall::Installed,
    })
}

/// Moves `file` to the first free `<file>.bak`, `<file>.bak.2`, ….
fn back_up(file: &Path) -> Result<PathBuf, WebError> {
    let name = |n: u32| {
        let mut s = file.as_os_str().to_owned();
        s.push(if n == 1 { ".bak".to_owned() } else { format!(".bak.{n}") });
        PathBuf::from(s)
    };
    let backup = (1..).map(name).find(|p| !p.exists()).expect("unbounded");
    std::fs::rename(file, &backup).map_err(|source| WebError::Io { op: "back up", path: file.to_owned(), source })?;
    Ok(backup)
}

fn write_bundled(webroot: &Path) -> Result<(), WebError> {
    for rel in Webapp::iter() {
        let file = Webapp::get(&rel).expect("listed embedded file");
        let path = join(webroot, &rel);
        let io = |op, source| WebError::Io { op, path: path.clone(), source };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| io("create dir for", e))?;
        }
        let mut part = path.clone().into_os_string();
        part.push(".filepart");
        std::fs::write(&part, &file.data).map_err(|e| io("write", e))?;
        std::fs::rename(&part, &path).map_err(|e| io("replace", e))?;
    }
    Ok(())
}

/// Rewrites the webroot `settings.json` from `config` and the maps (id, sorting), or with
/// `update-settings-file: false` merges into the existing file. `version` is BlueMap's (e.g. [`WEBAPP_VERSION`]).
pub fn write_settings(
    webroot: &Path,
    version: &str,
    config: &WebappConfig,
    maps: &[(&str, i32)],
) -> Result<(), WebError> {
    let path = webroot.join("settings.json");
    let io = |op, source| WebError::Io { op, path: path.clone(), source };
    let existing = match std::fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(io("read", e)),
    };
    let json = WebappSettings::create_or_update(version, config, maps, existing.as_deref())?.to_json()?;
    std::fs::create_dir_all(webroot).map_err(|e| io("create dir for", e))?;
    std::fs::write(&path, json).map_err(|e| io("write", e))
}
