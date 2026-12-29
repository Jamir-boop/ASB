//! `test/platform-paths.test.mjs`: the folder of the Claude app.

use std::io;

use asb_core::claude::desktop::default_claude_app_dir;
use asb_core::platform::Platform::{Linux, Windows};

use crate::support::env;

const HOME: &str = r"C:\Users\a";
const ROAMING: &str = r"C:\Users\a\AppData\Roaming\Claude";
const PACKAGES: &str = r"C:\Users\a\AppData\Local\Packages";

#[test]
fn on_windows_the_claude_app_folder_is_the_classic_one_or_the_first_store_package_that_has_it() {
    let store = |name: &str| format!(r"{PACKAGES}\{name}\LocalCache\Roaming\Claude");
    let values = env(&[("APPDATA", r"C:\Users\a\AppData\Roaming"), ("LOCALAPPDATA", r"C:\Users\a\AppData\Local")]);
    let check = |existing: &[&str], names: &[&str]| {
        let list = |folder: &str| {
            assert_eq!(folder, PACKAGES);
            Ok(names.iter().map(|name| (*name).to_owned()).collect())
        };
        default_claude_app_dir(Windows, HOME, &values, |file| existing.contains(&file), list)
    };
    let (store_a, store_b) = (store("Claude_a"), store("Claude_b"));
    assert_eq!(check(&[ROAMING, &store_b], &["Claude_b"]), ROAMING);
    assert_eq!(check(&[&store_a, &store_b], &["Claude_b", "Other", "Claude_a"]), store_a);
    assert_eq!(check(&[&store_b], &["Claude_a", "Claude_b"]), store_b);
    assert_eq!(check(&[], &["Claude_a"]), ROAMING);
    let missing = |_: &str| Err(io::ErrorKind::NotFound.into());
    assert_eq!(default_claude_app_dir(Windows, HOME, &env(&[]), |_| false, missing), ROAMING);
    assert_eq!(default_claude_app_dir(Linux, "/home/test", &env(&[]), |_| false, missing), "/home/test/.config/Claude");
}
