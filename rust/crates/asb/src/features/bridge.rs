//! ASB Bridge as one feature: what the installers of `asb bridge` found, and the steps for each app.

use std::io;

use asb_core::platform::{Env, Platform, env_text};

use crate::bridge_install::{
    BridgeOptions, ClaudeStatus, CodexResult, CodexStatus, OpencodeStatus, PiInstall, PiStatus, SkillState, install,
    next_steps, status, status_agy, status_pi, uninstall,
};
use crate::group::shown;

/// The apps that ASB found, with the state of ASB Bridge in each one.
#[derive(Clone, Debug, PartialEq)]
pub struct BridgeState {
    pub codex: Vec<CodexStatus>,
    pub claude: Option<ClaudeStatus>,
    pub opencode: Option<OpencodeStatus>,
    pub is_agy_registered: bool,
    pub pi: PiStatus,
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
    fn pi(&self) -> io::Result<PiStatus>;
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
        Ok(BridgeState {
            codex: status.codex,
            claude: Some(status.claude).filter(|claude| claude.detected),
            opencode: Some(status.opencode).filter(|opencode| opencode.detected),
            is_agy_registered: status.agy.registered,
            pi: status.pi,
        })
    }

    fn is_agy_registered(&self) -> io::Result<bool> {
        Ok(status_agy(&self.state_options(), self.root, None, &Default::default())?.registered)
    }

    fn pi(&self) -> io::Result<PiStatus> {
        status_pi(&self.state_options(), self.root, &Default::default())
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
    for CodexStatus { home, is_installed, warning, .. } in &state.codex {
        if *is_installed {
            print(&format!("Codex {home}: already installed"));
            has_existing = true;
        } else if let Some(warning) = warning {
            warn(home, warning);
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
    if let Some(ClaudeStatus { home, skill, .. }) = &state.claude {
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
    if let Some(OpencodeStatus { config, plugin, warning, .. }) = &state.opencode {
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
