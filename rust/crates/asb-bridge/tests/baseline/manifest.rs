//! The part of `bridge/test/manifest.test.ts` for `version.ts`: the other tests name only files of the plugin.

use asb_bridge::version::VERSION;
use asb_core::js;

#[test]
fn the_version_is_the_one_of_the_plugin_manifest() {
    let manifest = js::parse(include_str!("../../../../../bridge/.codex-plugin/plugin.json")).unwrap();
    assert_eq!(manifest["version"], *VERSION);
}
