//! ASB Bridge as one feature: what the installers of `asb bridge` found, and the steps for each app.

use std::io;

use asb_core::platform::{Env, Platform, env_text};

use crate::bridge_install::{
    BridgeOptions, CodexResult, PiInstall, SkillState, install, next_steps, status, status_agy, status_pi, uninstall,
};
use crate::group::shown;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexHome {
    pub home: String,
    pub is_installed: bool,
    pub warning: Option<String>,
    /// A running Codex starts the plugin of 1.x and has no Bun on its PATH.
    pub is_without_bun: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeHome {
    pub home: String,
    pub skill: SkillState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpencodeConfig {
    pub config: String,
    pub plugin: SkillState,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiState {
    pub is_detected: bool,
    /// `missing`, `modified`, `old`, or `current`
    pub extension: &'static str,
    pub directory: String,
}

/// The apps that ASB found, with the state of ASB Bridge in each one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeState {
    pub codex: Vec<CodexHome>,
    pub claude: Option<ClaudeHome>,
    pub opencode: Option<OpencodeConfig>,
    pub is_agy_registered: bool,
    pub pi: PiState,
}

/// The result of `uninstall_apps`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemovedApps {
    pub codex: Vec<CodexResult>,
    pub has_opencode: bool,
}

/// The installers of ASB Bridge. Tests give their own.
pub trait Bridge {
    fn status(&self) -> io::Result<BridgeState>;
    fn is_agy_registered(&self) -> io::Result<bool>;
    fn pi(&self) -> io::Result<PiState>;
    fn install_codex(&self, home: &str) -> io::Result<Option<CodexResult>>;
    fn install_claude(&self, home: &str) -> io::Result<()>;
    /// Gives the version.
    fn install_opencode(&self, config: &str) -> io::Result<String>;
    fn install_agy(&self) -> io::Result<()>;
    fn install_pi(&self) -> io::Result<PiInstall>;
    /// Removes it from Codex, Claude Code, and OpenCode.
    fn uninstall_apps(&self, state: &BridgeState) -> io::Result<RemovedApps>;
    fn uninstall_agy(&self) -> io::Result<()>;
    fn uninstall_pi(&self) -> io::Result<()>;
}

/// The installers of this PC. They print nothing.
pub struct AsbBridge<'a> {
    pub env: &'a Env,
    pub home: &'a str,
    pub platform: Platform,
    pub root: &'a str,
}

impl<'a> AsbBridge<'a> {
    fn options(&self) -> BridgeOptions<'a> {
        BridgeOptions {
            platform: self.platform,
            os_home: Some(self.home),
            source_root: Some(self.root),
            print: &|_| {},
            ..BridgeOptions::new(self.env)
        }
    }

    fn state_options(&self) -> BridgeOptions<'a> {
        BridgeOptions { home: Some(self.home), ..self.options() }
    }
}

impl Bridge for AsbBridge<'_> {
    fn status(&self) -> io::Result<BridgeState> {
        // `None` is this folder too, for a home folder that has no name.
        let claude_home = match env_text(self.env, "CLAUDE_CONFIG_DIR") {
            "" if self.home.is_empty() => None,
            "" => Some(asb_core::path::join(&[self.home, ".claude"])),
            folder => Some(folder.to_owned()),
        };
        let status = status(&BridgeOptions { claude_home, ..self.state_options() })?;
        let (claude, opencode) = (status.claude, status.opencode);
        Ok(BridgeState {
            codex: status
                .codex
                .into_iter()
                .map(|codex| CodexHome {
                    home: codex.home,
                    is_installed: codex.is_installed,
                    warning: codex.warning.map(str::to_owned),
                    is_without_bun: codex.bun_on_app_server_path == Some(false),
                })
                .collect(),
            claude: claude.detected.then_some(ClaudeHome { home: claude.home, skill: claude.skill }),
            opencode: opencode.detected.then(|| OpencodeConfig {
                config: opencode.config,
                plugin: opencode.plugin,
                warning: opencode.warning.map(str::to_owned),
            }),
            is_agy_registered: status.agy.registered,
            pi: PiState {
                is_detected: status.pi.detected,
                extension: status.pi.extension.as_str(),
                directory: status.pi.directory,
            },
        })
    }

    fn is_agy_registered(&self) -> io::Result<bool> {
        Ok(status_agy(&self.state_options(), self.root, None, &Default::default())?.registered)
    }

    fn pi(&self) -> io::Result<PiState> {
        let pi = status_pi(&self.state_options(), self.root, &Default::default())?;
        Ok(PiState { is_detected: pi.detected, extension: pi.extension.as_str(), directory: pi.directory })
    }

    fn install_codex(&self, home: &str) -> io::Result<Option<CodexResult>> {
        Ok(install(&BridgeOptions { codex_homes: vec![home.to_owned()], ..self.options() })?.codex.pop())
    }

    fn install_claude(&self, home: &str) -> io::Result<()> {
        install(&BridgeOptions { claude_home: Some(home.to_owned()), ..self.options() }).map(|_| ())
    }

    fn install_opencode(&self, config: &str) -> io::Result<String> {
        let options = BridgeOptions { opencode: true, opencode_config: Some(config.to_owned()), ..self.options() };
        let installed = install(&options)?.opencode;
        Ok(shown(installed.and_then(|opencode| opencode.version).as_ref()))
    }

    fn install_agy(&self) -> io::Result<()> {
        install(&BridgeOptions { agy: true, ..self.options() }).map(|_| ())
    }

    fn install_pi(&self) -> io::Result<PiInstall> {
        let installed = install(&BridgeOptions { pi: true, ..self.options() })?.pi;
        installed.ok_or_else(|| io::Error::other("ASB did not install its Pi extension."))
    }

    fn uninstall_apps(&self, state: &BridgeState) -> io::Result<RemovedApps> {
        let removed = uninstall(&BridgeOptions {
            codex_homes: state.codex.iter().map(|codex| codex.home.clone()).collect(),
            claude_home: state.claude.as_ref().map(|claude| claude.home.clone()),
            opencode: state.opencode.is_some(),
            opencode_config: state.opencode.as_ref().map(|opencode| opencode.config.clone()),
            ..self.options()
        })?;
        Ok(RemovedApps { codex: removed.codex, has_opencode: removed.opencode.is_some() })
    }

    fn uninstall_agy(&self) -> io::Result<()> {
        uninstall(&BridgeOptions { agy: true, ..self.options() }).map(|_| ())
    }

    fn uninstall_pi(&self) -> io::Result<()> {
        uninstall(&BridgeOptions { pi: true, ..self.options() }).map(|_| ())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BridgeSetup {
    /// ASB Bridge is not in one of the apps.
    pub has_failure: bool,
    pub has_install: bool,
}

/// Installs ASB Bridge in each app that does not have it. A failed app does not stop the next one.
pub fn setup_bridge(state: &BridgeState, bridge: &dyn Bridge, print: &dyn Fn(&str)) -> BridgeSetup {
    if state.codex.is_empty() && state.claude.is_none() && state.opencode.is_none() {
        print(
            "ASB did not find Codex, Claude Code, or OpenCode on this PC. To install ASB Bridge later, run: asb setup --only bridge",
        );
        return BridgeSetup::default();
    }
    let mut has_failure = false;
    let mut has_existing = false;
    let (mut has_codex, mut has_claude, mut has_opencode) = (false, false, false);
    let mut warn = |place: &str, message: &str| {
        print(&format!("Warning: {place}: {message}"));
        has_failure = true;
    };
    for CodexHome { home, is_installed, warning, is_without_bun } in &state.codex {
        if *is_installed {
            print(&format!("Codex {home}: already installed"));
            has_existing = true;
        } else if let Some(warning) = warning {
            warn(home, warning);
        } else if *is_without_bun {
            warn(
                home,
                "a running Codex cannot find Bun. Make Bun visible to desktop apps and restart Codex, then run asb setup --only bridge.",
            );
        } else {
            match bridge.install_codex(home) {
                Ok(Some(CodexResult::Skipped { warning, .. })) => warn(home, &warning),
                Ok(Some(CodexResult::Installed { .. })) => {
                    print(&format!("Codex {home}: installed"));
                    has_codex = true;
                }
                Ok(_) => {}
                Err(error) => warn(home, &error.to_string()),
            }
        }
    }
    if let Some(ClaudeHome { home, skill }) = &state.claude {
        match skill {
            SkillState::Ok | SkillState::Modified => {
                print(&format!("Claude {home}: already installed"));
                has_existing = true;
            }
            SkillState::Foreign => warn(home, "skills/bridge is not from ASB. Setup does not change it."),
            SkillState::Missing => match bridge.install_claude(home) {
                Ok(()) => {
                    print(&format!("Claude {home}: installed"));
                    has_claude = true;
                }
                Err(error) => warn(home, &error.to_string()),
            },
        }
    }
    if let Some(OpencodeConfig { config, plugin, warning }) = &state.opencode {
        match (plugin, warning) {
            (SkillState::Ok | SkillState::Modified, _) => {
                print(&format!("OpenCode {config}: already installed"));
                has_existing = true;
            }
            (SkillState::Foreign, _) => {
                warn(config, "plugins/asb-bridge is not from ASB. Setup does not change it.");
            }
            (SkillState::Missing, Some(warning)) => warn(config, warning),
            (SkillState::Missing, None) => match bridge.install_opencode(config) {
                Ok(version) => {
                    print(&format!("OpenCode {config}: installed {version}"));
                    has_opencode = true;
                }
                Err(error) => warn(config, &error.to_string()),
            },
        }
    }
    let has_install = has_codex || has_claude || has_opencode;
    if has_install {
        next_steps(has_codex, has_claude, has_opencode).split('\n').for_each(print);
    }
    if has_existing {
        print("Setup does not change an existing ASB Bridge. To see its state, run: asb bridge status");
    }
    BridgeSetup { has_failure, has_install }
}
