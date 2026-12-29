//! The parts of the widgets that need no display, ported from test/asb_native_test.py (`SnapshotWatchCheck`, and the markup of
//! `test_chat_markdown`) and test/asb_native_logic_test.py (`WindowsIconChecks`).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use asb_board::ui::helpers::{c_text, hex_color, rgba};
use asb_board::ui::icons::{User32, set_icons_of_file};
use asb_board::ui::markdown_view::md_markup;
use asb_board::ui::snapshot::{SnapshotError, SnapshotWatch};
use serde_json::Value;

const NO_CONTENT: &str = "The native window has no rendered content.";
const SAVED: Result<&str, String> = Ok("Saved the native ASB window image.");

/// The answers for each frame time, and the number of saves. A fake save gives the next of `results`.
fn frames(
    results: Vec<Result<(), SnapshotError>>,
    times: impl IntoIterator<Item = i64>,
) -> (Vec<Option<Result<&'static str, String>>>, usize) {
    let watch = SnapshotWatch::new("board.png".into());
    let (saves, mut results) = (Cell::new(0), results.into_iter());
    let mut save = |output: &Path| {
        assert_eq!(output, "board.png");
        saves.set(saves.get() + 1);
        results.next().unwrap()
    };
    (times.into_iter().map(|now| watch.tick_at(now, &mut save)).collect(), saves.get())
}

fn no_content() -> Result<(), SnapshotError> {
    Err(SnapshotError::NoImage(NO_CONTENT))
}

#[test]
fn nothing_is_saved_until_the_settle_time_after_the_first_frame_has_passed() {
    // The first tick is the first frame with the dashboard; the time of the first frame is not the start of the clock.
    assert_eq!(frames(vec![Ok(())], [5_000_000, 5_016_000, 5_100_000, 5_249_999]), (vec![None; 4], 0));
    assert_eq!(frames(vec![Ok(())], [5_000_000, 5_249_999, 5_250_000]), (vec![None, None, Some(SAVED)], 1));
}

#[test]
fn a_save_with_no_content_runs_again_on_the_next_frame_and_the_image_is_saved_once() {
    let results = vec![no_content(), no_content(), Ok(())];
    // An answer ends the tick callback: GTK calls it no more, so there is no second save.
    assert_eq!(frames(results, [0, 250_000, 266_000, 282_000]), (vec![None, None, None, Some(SAVED)], 3));
}

#[test]
fn the_tries_stop_at_the_limit_with_the_error_line_and_no_image() {
    let times: Vec<i64> = (0..10_000_000).step_by(16_000).chain([10_000_000]).collect();
    let (mut answers, saves) = frames(vec![no_content(); times.len()], times.clone());
    // The frames before 10 s keep the callback; the frame at 10 s gives the error once and ends it.
    assert_eq!(answers.pop().unwrap(), Some(Err(format!("Cannot save the native GTK image: {NO_CONTENT}"))));
    assert!(answers.iter().all(Option::is_none));
    assert_eq!(saves, times.iter().filter(|time| **time >= 250_000).count());
    // One frame before the limit still tries again.
    assert_eq!(frames(vec![no_content(); 2], [0, 250_000, 9_999_999]).0, [None, None, None]);
}

#[test]
fn an_error_that_is_not_a_missing_frame_ends_at_once() {
    let error = SnapshotError::Other("The disk is full.".into());
    let expected = Some(Err("Cannot save the native GTK image: The disk is full.".into()));
    assert_eq!(frames(vec![Err(error)], [0, 250_000]), (vec![None, expected], 1));
}

#[test]
fn turn_text_is_escaped_and_only_a_web_link_has_a_link_tag() {
    assert_eq!(md_markup("a\0b <x>", "#000000"), "a\u{fffd}b &lt;x&gt;");
    let text = "Plain <b>tag</b> & <span>x</span> with **bold**, [link](https://example.test/a?b=1&c=2), and [no](javascript:alert)";
    let markup = md_markup(text, "#000000");
    assert!(markup.contains("&lt;b&gt;tag&lt;/b&gt; &amp; &lt;span&gt;"));
    assert!(markup.contains(r#"<a href="https://example.test/a?b=1&amp;c=2">link</a>"#));
    assert_eq!(markup.matches("<a ").count(), 1);
}

#[test]
fn the_markup_is_equal_to_the_baseline() {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-widgets.json");
    let file = std::env::var_os("ASB_BOARD_WIDGETS").unwrap_or(fixture.into());
    let data: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let rows = data["markdown"].as_array().unwrap();
    assert!(rows.len() > 400);
    for row in rows {
        let [text, expected] = [0, 1].map(|index| row[index].as_str().unwrap());
        assert_eq!(md_markup(text, "#303030"), expected, "{text:?}");
    }
}

#[derive(Default)]
struct FakeUser32 {
    broken_size: i32,
    loaded: RefCell<Vec<(PathBuf, i32)>>,
    sent: RefCell<Vec<(isize, usize, isize)>>,
}

impl User32 for FakeUser32 {
    fn system_metric(&self, index: i32) -> i32 {
        match index {
            11 => 40,
            49 => 20,
            _ => panic!("another metric"),
        }
    }

    fn load_icon(&self, file: &Path, size: i32) -> isize {
        self.loaded.borrow_mut().push((file.into(), size));
        if size == self.broken_size { 0 } else { size as isize * 100 }
    }

    fn set_window_icon(&self, window: isize, kind: usize, icon: isize) {
        self.sent.borrow_mut().push((window, kind, icon));
    }
}

#[test]
fn big_and_small_icons_use_system_sizes() {
    let user32 = FakeUser32::default();
    set_icons_of_file(&user32, 4321, Path::new("asb.ico"));
    assert_eq!(*user32.loaded.borrow(), [("asb.ico".into(), 40), ("asb.ico".into(), 20)]);
    assert_eq!(*user32.sent.borrow(), [(4321, 1, 4000), (4321, 0, 2000)]);
    let user32 = FakeUser32 { broken_size: 40, ..FakeUser32::default() };
    set_icons_of_file(&user32, 4321, Path::new("asb.ico"));
    assert_eq!(*user32.sent.borrow(), [(4321, 0, 2000)]);
}

#[test]
fn colors_and_texts_take_any_value() {
    for value in 0..=255 {
        let color = format!("#{value:02x}{:02x}{:02x}", 255 - value, value / 2);
        assert_eq!(hex_color(&rgba(&color)), color);
    }
    for text in ["", "no color", "#12345g", "red\0"] {
        let expected = if text.starts_with("red") { [1.0, 0.0, 0.0, 1.0] } else { [0.0; 4] };
        let color = rgba(text);
        assert_eq!([color.red(), color.green(), color.blue(), color.alpha()], expected, "{text:?}");
    }
    assert_eq!(["a\0b", "\0", "", "é"].map(c_text), ["a", "", "", "é"]);
}
