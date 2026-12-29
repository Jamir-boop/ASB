//! `src/data-cache.mjs` has no test file of its own. The expected values are from `fixtures/make-node-values.mjs`, which plays the same
//! random steps on the baseline cache.

use asb_core::data_cache::{SourceCache, file_signature, path_signature, remember_bounded};
use indexmap::IndexMap;
use serde_json::Value;

use crate::node_values::VALUES;

#[test]
fn the_source_cache_keeps_the_same_keys_in_the_same_order_as_the_baseline() {
    let steps = VALUES["cache"].as_array().unwrap();
    assert!(steps.len() >= 60);
    let mut cache = SourceCache::new(3);
    let mut bounded = IndexMap::new();
    for (index, row) in steps.iter().enumerate() {
        let [name, key, scope, limit, result, keys, bounded_keys] = row.as_array().unwrap().as_slice() else {
            panic!("{row}")
        };
        let (key, scope) = (key.as_str().unwrap(), scope.as_str().unwrap());
        let limit = limit.as_u64().map(|limit| limit as usize);
        let got = match name.as_str().unwrap() {
            "get" => cache.get(key, scope, limit).map_or(Value::Null, Value::from),
            "delete" => cache.delete(key).into(),
            other => {
                match other {
                    "remember" => cache.remember(key, index, scope, limit),
                    "dropScope" => cache.drop_scope(scope),
                    "retainScopes" => cache.retain_scopes(["".into(), scope.into(), "s1".into()]),
                    "clear" => cache.clear(),
                    other => panic!("{other}"),
                }
                Value::Null
            }
        };
        assert_eq!(&got, result, "step {index} {row}");
        assert_eq!(&Value::from_iter(cache.keys().cloned()), keys, "step {index} {row}");
        remember_bounded(&mut bounded, key.to_owned(), index, limit.unwrap_or(3));
        assert_eq!(&Value::from_iter(bounded.keys().cloned()), bounded_keys, "step {index} {row}");
    }
}

/// The caches of 1.26.0 hold `mtimeMs` as Node.js gives it. The values are `stat(file)` of Node.js 24 after `touch -d @<time>`.
#[cfg(unix)]
#[test]
fn file_times_have_the_bits_of_node() {
    use asb_core::data_cache::{StatSignature, stat_signature};
    use asb_core::js;

    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a");
    std::fs::write(&file, "12345").unwrap();
    for (seconds, nanoseconds, text) in [
        (1_784_814_496, 927_989_500, "1784814496927.9895"),
        (1_766_400_000, 123_456_789, "1766400000123.4568"),
        (1_766_400_000, 999_999_999, "1766400001000"),
        (1_766_400_000, 0, "1766400000000"),
        (1_766_400_000, 1, "1766400000000"),
    ] {
        let time = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanoseconds);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        let signature = stat_signature(&std::fs::metadata(&file).unwrap());
        assert_eq!(js::number_text(signature.mtime_ms), text);
        assert_eq!(signature.size, 5.0);
        assert!(signature.ino > 0.0 && signature.ctime_ms > signature.mtime_ms - 1e12);
        assert_eq!(signature, stat_signature(&std::fs::metadata(&file).unwrap()));
        assert_ne!(signature, StatSignature { ctime_ms: 0.0, ..signature });
    }
}

/// The baseline cache with the same steps has 9 entries after the loop, and no `k8` after `dropScope('s8')`.
#[test]
fn a_read_of_all_values_and_a_change_of_one_do_not_change_the_owners() {
    let mut cache = SourceCache::new(32);
    for index in 0..9 {
        cache.remember(&format!("k{index}"), index, &format!("s{index}"), None);
    }
    let all: Vec<_> = cache.iter().map(|(key, value)| (key.clone(), *value)).collect();
    assert_eq!(all, (0..9).map(|index| (format!("k{index}"), index)).collect::<Vec<_>>());
    cache.iter_mut().for_each(|(_, value)| *value += 10);
    *cache.peek_mut("k8").unwrap() += 1;
    assert_eq!(cache.peek_mut("missing"), None);
    assert_eq!(cache.iter().map(|(_, value)| *value).sum::<i32>(), 36 + 90 + 1);
    cache.drop_scope("s8");
    assert_eq!((cache.len(), cache.contains_key("k8")), (8, false));
}

/// The signature that also works on Windows: another file with the same size and time in the place of the old one is another file.
#[test]
fn a_replaced_file_has_another_signature() {
    let folder = tempfile::tempdir().unwrap();
    let (file, other) = (folder.path().join("a"), folder.path().join("b"));
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_766_400_000);
    for path in [&file, &other] {
        std::fs::write(path, "12345").unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }
    let before = path_signature(&file).unwrap();
    let open = std::fs::File::open(&file).unwrap();
    assert_eq!(file_signature(&open).unwrap(), before);
    std::fs::rename(&other, &file).unwrap();
    let after = path_signature(&file).unwrap();
    assert_eq!((after.size, after.mtime_ms, after.dev), (5.0, 1_766_400_000_000.0, before.dev));
    assert_ne!(after.ino, before.ino);
    assert_ne!(after.ino, 0.0);
    assert!(path_signature(folder.path().join("missing")).is_err());
}
