use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::config::keybinds::KeybindConfig;
use crate::config::{config_file_path, Settings};

#[derive(Deserialize)]
struct RawConfig {
    #[serde(flatten)]
    settings: Settings,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for ConfigError {}

/// Single-read loader: reads the config file once and splits into Settings +
/// KeybindConfig. Missing file -> Ok(defaults) (clean install). Malformed
/// TOML or invalid field -> Err (caller logs and keeps old config).
pub fn load() -> Result<(Settings, KeybindConfig), ConfigError> {
    load_from(&config_file_path())
}

pub fn load_from(path: &Path) -> Result<(Settings, KeybindConfig), ConfigError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::info!("No config file at '{}'. Using defaults.", path.display());
            return Ok((Settings::default(), KeybindConfig::default()));
        }
        Err(e) => {
            return Err(ConfigError(format!(
                "Failed to read config '{}': {}",
                path.display(),
                e
            )))
        }
    };

    let raw: RawConfig = toml::from_str(&contents).map_err(|e| {
        ConfigError(format!(
            "Failed to parse config '{}': {}",
            path.display(),
            e
        ))
    })?;

    Ok((raw.settings, keybinds_from_extra(path, &raw.extra)?))
}

/// The one keybind decode, shared by startup and reload. The strict loader
/// used to extract ONLY a `[keybinds]` section while the startup scrape saw
/// the whole file, so a `reload-config` silently replaced every documented
/// top-level bind with defaults. Now both shapes are one behavior wherever
/// the file is read.
fn keybinds_from_extra(
    path: &Path,
    extra: &BTreeMap<String, toml::Value>,
) -> Result<KeybindConfig, ConfigError> {
    // The docs' primary convention is top-level `key = "action"` rows.
    // `Settings` fields were already consumed by `RawConfig`, so any string
    // remaining in `extra` (except the `[keybinds]` section) is a keybind row.
    // Non-string values (e.g. unknown tables/arrays) are skipped.
    let top_level_pairs = extra.iter().filter_map(|(k, v)| {
        if k == "keybinds" {
            return None;
        }
        v.as_str().map(|action| (k.as_str(), action))
    });
    let mut config = crate::config::keybinds::try_from_pairs(top_level_pairs)
        .map_err(|e| ConfigError(format!("Invalid keybinds in '{}': {}", path.display(), e)))?;

    // The optional `[keybinds]` table adds its own rows on top.
    if let Some(section) = extra.get("keybinds") {
        let table = section.as_table().ok_or_else(|| {
            ConfigError(format!(
                "Invalid [keybinds] section in '{}': expected a table",
                path.display()
            ))
        })?;
        let section_pairs = table
            .iter()
            .map(|(k, v)| {
                let action = v.as_str().ok_or_else(|| {
                    ConfigError(format!(
                        "Invalid [keybinds] section in '{}': value for '{}' must be a string",
                        path.display(),
                        k
                    ))
                })?;
                Ok((k.as_str(), action))
            })
            .collect::<Result<Vec<_>, ConfigError>>()?;
        let extra_binds = crate::config::keybinds::try_from_pairs(section_pairs).map_err(|e| {
            ConfigError(format!(
                "Invalid [keybinds] section in '{}': {}",
                path.display(),
                e
            ))
        })?;
        config.bindings.extend(extra_binds.bindings);
    }

    // Zero decoded rows = the file never speaks a keybind — fall back to
    // the built-in set, announced. The decode used to return an empty
    // binding list for a present-but-keybindless file, and every chord
    // (alt-1.., alt-h/j/k/l…) went from "matched" to pass-through with
    // nothing explainable in the log but the missing `Keybind matched`
    // line. A present file is not an opt-out; it just isn't opt-in
    // either.
    if config.bindings.is_empty() {
        log::info!(
            "No keybinds defined in '{}' — using the built-in default set.",
            path.display()
        );
        return Ok(KeybindConfig::default());
    }
    Ok(config)
}

/// The startup-shape decode — the one place "I can't use the config file"
/// becomes "built-in defaults, out loud". Historically the four startup
/// call sites each had their own recovery policy and their own log line
/// (one of them nearly silent), and nothing marked the decoded file as
/// absent — the user running with `gap_outer = 5` in a file the daemon
/// never found learned nothing. Recovery is recoverable, but never
/// default-quiet: every fallback names the path and the docs.
///
/// The reload path keeps its strict sibling (`load`): there a failure
/// keeps the previous config instead — the file the daemon is already
/// running on is the better fall-through, and "everyone's binds vanished"
/// beats "retry loop during an editor save".
pub fn resolve() -> (Settings, KeybindConfig) {
    resolve_from(&config_file_path())
}

pub fn resolve_from(path: &Path) -> (Settings, KeybindConfig) {
    match load_from(path) {
        Ok(pair) => pair,
        Err(e) => {
            log::warn!("Config unusable, running built-in defaults (docs/configuration.md): {e}. Fix it, then `pengwm reload-config`.");
            (Settings::default(), KeybindConfig::default())
        }
    }
}

#[cfg(test)]
#[path = "tests/loader.rs"]
mod tests;
