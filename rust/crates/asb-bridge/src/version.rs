//! The version of the Bridge. `bridge/package.json` owns it, and `.codex-plugin/plugin.json` has the same one.

use std::sync::LazyLock;

use asb_core::js;

pub static VERSION: LazyLock<String> = LazyLock::new(|| {
    let manifest = js::parse(include_str!("../../../../bridge/package.json")).expect("a good manifest");
    manifest["version"].as_str().expect("a version").to_owned()
});
