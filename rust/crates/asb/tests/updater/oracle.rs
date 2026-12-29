//! 500 random stories, and 5 with an entry that no copy takes, against the updater of 1.26.0 (`fixtures/make-package-update.mjs`): the same calls, signals, log lines, waits, and state, for an old install
//! with the names of 1.26.0 and for one with the names of 2.x. The world gives the commands of 2.x back with the names of 1.26.0.

use serde_json::Value;

use super::world::{Names, World};

/// Equal neighbours are one entry with their number.
fn all(items: &Value) -> Vec<String> {
    let items = items.as_array().unwrap().iter().map(|item| match item {
        Value::Array(item) => (item[0].as_str().unwrap(), item[1].as_u64().unwrap() as usize),
        item => (item.as_str().unwrap(), 1),
    });
    items.flat_map(|(item, times)| std::iter::repeat_n(item.to_owned(), times)).collect()
}

#[test]
fn the_updater_plays_500_stories_as_1_26_0() {
    let fixture: Value = serde_json::from_str(include_str!("../fixtures/package-update.json")).unwrap();
    let stories = fixture["stories"].as_array().unwrap();
    assert_eq!(stories.len(), 505);
    for (index, item) in stories.iter().enumerate() {
        let (story, wanted) = (&item["story"], &item["result"]);
        if story["entry"].is_string() && rustix::process::geteuid().is_root() {
            // Root can read each file.
            continue;
        }
        for names in [Names::Of1x, Names::Of2x] {
            let world = World::new(story, &fixture["lines"], names);
            let played = world.play();
            assert_eq!(played.calls, all(&wanted["calls"]), "{index} {names:?} {story}");
            assert_eq!(played.lines, all(&wanted["lines"]), "{index} {names:?} {story}");
            assert_eq!(played.is_done, wanted["done"] == true, "{index} {names:?}");
            assert_eq!(played.state, wanted["state"], "{index} {names:?}");
            assert_eq!(played.clock, wanted["clock"].as_i64().unwrap(), "{index} {names:?}");
        }
    }
}
