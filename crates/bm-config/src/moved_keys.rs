//! BlueMap 5.21 moved `update-cooldown` and `full-update-interval` from `plugin.conf` to `core.conf`; upstream then
//! ignores them in an unmigrated `plugin.conf`. Beyond upstream (docs/15): use them until `core.conf` sets its own.

use std::path::Path;

use serde::Deserialize;

use crate::config::CoreConfig;
use crate::error::ConfigError;
use crate::load::load_config;

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct MovedKeys {
    update_cooldown: Option<i32>,
    full_update_interval: Option<i32>,
}

/// Copies each moved key `plugin_file` sets and `core_file` lacks into `core`; returns one warning per moved key
/// still in `plugin_file`.
pub(crate) fn apply_moved_plugin_keys(
    core: &mut CoreConfig,
    core_file: &Path,
    plugin_file: &Path,
) -> Result<Vec<String>, ConfigError> {
    let in_plugin: MovedKeys = load_config(plugin_file)?;
    let in_core: MovedKeys = load_config(core_file)?;
    let keys = [
        ("update-cooldown", in_plugin.update_cooldown, in_core.update_cooldown, &mut core.update_cooldown),
        (
            "full-update-interval",
            in_plugin.full_update_interval,
            in_core.full_update_interval,
            &mut core.full_update_interval,
        ),
    ];
    let mut warnings = Vec::new();
    for (key, plugin_value, core_value, field) in keys {
        let Some(plugin_value) = plugin_value else { continue };
        let what = if core_value.is_some() {
            "core.conf sets it too, so the plugin.conf value is ignored".to_owned()
        } else {
            *field = plugin_value;
            format!("using its value {plugin_value} until core.conf sets one")
        };
        warnings.push(format!(
            "{}: '{key}' belongs in core.conf since BlueMap 5.21; {what}. Move it to {}",
            plugin_file.display(),
            core_file.display()
        ));
    }
    Ok(warnings)
}
