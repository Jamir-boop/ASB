//! The `asb` command library: the engine process, the window launcher, the engine instance client, Linux user service/autostart,
//! desktop icon registration, `asb usage`, the per-user install and the release packages, and the hook programs of the agents.

pub use asb_engine::instance;

pub mod agent;
pub mod bridge_install;
pub mod desktop;
pub mod distros;
pub mod doctor;
pub mod engine;
pub mod engine_windows;
pub mod features;
pub mod follow;
pub mod group;
pub mod hook;
pub mod hook_agy;
pub mod hook_mcode;
pub mod hook_wait;
pub mod icon;
pub mod package;
pub mod package_build;
pub mod panel;
pub mod service;
pub mod setup;
mod signals;
pub mod updater;
pub mod usage;
