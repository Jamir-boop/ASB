//! `test/usage-ledger.test.mjs`, the two tests without the service.

use std::sync::Arc;

use asb_core::platform::Platform;
use asb_core::usage::Tokens;
use asb_core::usage::ledger::{RecordKey, Records, merge_records, rekey_records, usage_ledger_path};

use crate::support::env;

#[test]
fn usage_ledger_path_is_the_usage_folder_of_the_asb_config_folder_on_each_system() {
    let linux = usage_ledger_path(&env(&[("XDG_CONFIG_HOME", "/config")]), Platform::Linux, "/home/user");
    assert_eq!(linux, "/config/asb/usage/usage-ledger.json");
    let windows = usage_ledger_path(&env(&[("APPDATA", r"D:\Roaming")]), Platform::Windows, r"C:\Users\user");
    assert_eq!(windows, r"D:\Roaming\asb\usage\usage-ledger.json");
}

#[test]
fn the_re_key_equals_the_merge_by_the_larger_value_when_nothing_was_renamed_and_only_touches_renamed_apps() {
    let records = |list: &[(&str, &str, i64)]| -> Records {
        let record = |(app, model, uncached): &(&str, &str, i64)| {
            let tokens = Tokens { uncached: *uncached as f64, ..Tokens::default() };
            (RecordKey::new(1_792_497_600_000.0, (*app).into(), (*model).into()), tokens)
        };
        list.iter().map(record).collect()
    };
    // A file is gone (model a lost 40, model b is gone) and model c is new: the same as the merge by the larger value.
    let old = records(&[("pi", "a", 100), ("pi", "b", 50), ("claude", "x", 9)]);
    let live = records(&[("pi", "a", 60), ("pi", "c", 0), ("claude", "y", 3)]);
    let mut rekeyed = Arc::new(old.clone());
    assert!(!rekey_records(&mut rekeyed, &live));
    merge_records(Arc::make_mut(&mut rekeyed), &live);
    let mut merged = old;
    merge_records(&mut merged, &live);
    assert_eq!(*rekeyed, merged);
    // A rename moves the tokens: a -> a[200k+].
    let mut renamed = Arc::new(records(&[("pi", "a", 100), ("claude", "x", 9)]));
    assert!(rekey_records(&mut renamed, &records(&[("pi", "a[200k+]", 100), ("claude", "x[200k+]", 9)])));
    assert_eq!(*renamed, records(&[("claude", "x", 9)]));
}
