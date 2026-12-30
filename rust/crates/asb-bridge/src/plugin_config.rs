//! `asb-bridge.json`, which `asb bridge install` writes next to a plugin (OpenCode, Pi).

use std::sync::LazyLock;

use asb_core::path::join;
use asb_core::platform::{Env, env_text};
use asb_core::runtime_text::read_text;

use crate::platform::parse_json;
use crate::zod::{self, Field, Schema};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginConfig {
    pub claude_config_dir: String,
    pub state_dir: String,
}

/// The folders in the file, or the default ones for a missing or damaged file.
pub fn read_plugin_config(folder: &str, fallback_state_dir: &str, env: &Env) -> PluginConfig {
    static CONFIG: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("claudeConfigDir", Field::Needed(zod::text())), ("stateDir", Field::Needed(zod::text()))])
    });
    let read = || {
        let config = CONFIG.fit(&parse_json(&read_text(join(&[folder, "asb-bridge.json"])).ok()?).ok()?)?;
        Some(PluginConfig {
            claude_config_dir: config["claudeConfigDir"].as_str()?.to_owned(),
            state_dir: config["stateDir"].as_str()?.to_owned(),
        })
    };
    read().unwrap_or_else(|| PluginConfig {
        claude_config_dir: env
            .get("CLAUDE_CONFIG_DIR")
            .cloned()
            .unwrap_or_else(|| join(&[env_text(env, "HOME"), ".claude"])),
        state_dir: fallback_state_dir.to_owned(),
    })
}
