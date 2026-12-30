//! The card logic against `fixtures/board-cards.json`.

use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::path::Path;
use std::sync::LazyLock;

use asb_board::logic::cards::address::local_base_url;
use asb_board::logic::cards::bridge::{machine_bridge_line, profile_subtitle};
use asb_board::logic::cards::copy::*;
use asb_board::logic::cards::ellipsis::{card_title, ellipsis_cut};
use asb_board::logic::cards::motion::{
    CardMotion, column_moves, glide_epsilon, motion_offsets, number_key, number_key_rows, panel_place, popover_shift,
};
use asb_board::logic::cards::source_form::{SourceForm, source_edit_values, source_form_body, source_revision};
use asb_board::logic::cards::start::{StartClocks, first_cards_ms};
use asb_board::logic::cards::times::*;
use asb_board::logic::cards::*;
use asb_board::logic::colors::*;
use asb_board::logic::filters::*;
use asb_board::logic::layout_file::*;
use asb_board::logic::light::*;
use asb_board::logic::pets::*;
use asb_board::logic::py;
use asb_board::logic::row::Row;
use asb_board::logic::tooltip::*;
use asb_board::logic::zoom::*;
use asb_core::platform::Platform;
use serde_json::{Value, json};

use super::NOW;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-cards.json");
    // This reader keeps 1.0 as a float.
    py::json_loads(&std::fs::read_to_string(file).unwrap()).unwrap()
});

/// A result and the wanted one
type Pair = (Value, Value);

fn pair(got: impl Into<Value>, wanted: &Value) -> Pair {
    (got.into(), wanted.clone())
}

/// Runs `check` for each row of a table, and fails with the first rows whose result differs.
fn each(table: &str, mut check: impl FnMut(&[Value]) -> Vec<Pair>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    let mut failures = Vec::new();
    for row in rows {
        for (index, (got, wanted)) in check(row.as_array().unwrap()).into_iter().enumerate() {
            if got != wanted {
                let input: String = row.to_string().chars().take(3000).collect();
                failures.push(format!("{input}\n  result {index}\n  got    {got}\n  wanted {wanted}"));
            }
        }
    }
    let shown = failures[..failures.len().min(12)].join("\n");
    assert!(failures.is_empty(), "{table}: {} differ in {} rows\n{shown}", failures.len(), rows.len());
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn object(value: &Value) -> &Row {
    value.as_object().unwrap()
}

fn whole(value: &Value) -> i32 {
    value.as_i64().unwrap() as i32
}

fn float(value: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(str(value), 16).unwrap())
}

fn hex(value: f64) -> Value {
    format!("{:016x}", (value + 0.0).to_bits()).into()
}

fn point(value: &Value) -> (f64, f64) {
    (float(&value[0]), float(&value[1]))
}

fn triple(value: &Value) -> (f64, f64, f64) {
    (float(&value[0]), float(&value[1]), float(&value[2]))
}

/// `{"ok": value}` or `{"error": text}`
fn outcome<T: Into<Value>>(result: Result<T, impl ToString>) -> Value {
    result.map_or_else(|error| json!({ "error": error.to_string() }), |value| json!({ "ok": value.into() }))
}

#[test]
fn colors() {
    each("mixes", |row| {
        let (a, b) = (str(&row[0]), str(&row[1]));
        vec![
            pair(mix_color(a, b, float(&row[2])), &row[3]),
            pair(hex(contrast(a, b)), &row[4]),
            pair(hex(luminance(a)), &row[5]),
            pair(hex(lightness(a)), &row[6]),
        ]
    });
    each("edges", |row| {
        let [a, b, c, d] = [0, 1, 2, 3].map(|index| str(&row[index]));
        vec![
            pair(edge_color(a, b, float(&row[4]), &[c, d]), &row[5]),
            pair(contrast_floor(a, b, c, 4.5), &row[6]),
            pair(contrast_floor(a, b, c, 1.6), &row[7]),
            pair(display_source_color(a, &[c, d]).unwrap_or_default(), &row[8]),
        ]
    });
    each("guards", |row| vec![pair(accent_guard(str(&row[0]), str(&row[1]), str(&row[2])), &row[3])]);
    each("sourceColors", |row| vec![pair(outcome(validate_source_color(&row[0])), &row[1])]);
}

#[test]
fn values_that_are_no_option() {
    each("badOptions", |row| {
        let value = &row[0];
        vec![
            pair(outcome(validate_zoom(value)), &row[1]),
            pair(outcome(validate_column_width(value)), &row[2]),
            pair(outcome(validate_card_limit(value)), &row[3]),
            pair(outcome(validate_copy_kind(value)), &row[4]),
            pair(outcome(validate_pet(value)), &row[5]),
            pair(outcome(validate_mute_for(value)), &row[6]),
            pair(outcome(validate_drawer_for(value)), &row[7]),
        ]
    });
}

#[test]
fn places_and_motion() {
    each("columns", |row| {
        let [count, width, height, column, card] = [0, 1, 2, 3, 4].map(|index| whole(&row[index]));
        let rows = vec![Row::new(); count as usize];
        let packed = pack_columns(&rows, width.into(), height.into(), column, card);
        let parts: Vec<usize> = packed.parts.iter().map(|part| part.len()).collect();
        vec![pair(packed.columns, &row[5]), pair(packed.capacity, &row[6]), pair(parts, &row[7])]
    });
    each("columnMoves", |row| {
        let (removed, inserts) = column_moves(list(&row[0]), list(&row[1]));
        vec![pair(removed, &row[2]), pair(inserts.into_iter().map(|insert| json!(insert)).collect::<Vec<_>>(), &row[3])]
    });
    each("motions", |row| {
        let side = |value: &Value| -> HashMap<String, CardMotion> {
            list(value).iter().map(|card| (str(&card[0]).to_owned(), triple(&card[1]))).collect()
        };
        let mut offsets: Vec<_> = motion_offsets(&side(&row[0]), &side(&row[1])).into_iter().collect();
        offsets.sort_by(|a, b| a.0.cmp(&b.0));
        let offsets = offsets.into_iter().map(|(id, (x, y, alpha))| json!([id, [hex(x), hex(y), hex(alpha)]]));
        vec![pair(offsets.collect::<Vec<_>>(), &row[2])]
    });
    each("glides", |row| vec![pair(hex(glide_epsilon(float(&row[0]))), &row[1])]);
    each("popovers", |row| {
        let [x, width, popover, window] = [0, 1, 2, 3].map(|index| float(&row[index]));
        vec![pair(popover_shift(x, width, popover, window), &row[4])]
    });
    each("panels", |row| {
        let [x, y, width, height, window_width, window_height] = [0, 1, 2, 3, 4, 5].map(|index| float(&row[index]));
        let place = panel_place(x, y, width, height, window_width, window_height);
        let side = if place.is_below { "bottom" } else { "top" };
        vec![pair(place.x, &row[6]), pair(place.y, &row[7]), pair(side, &row[8])]
    });
    each("numberKeys", |row| vec![pair(number_key(row[0].as_u64().unwrap() as u32), &row[1])]);
    each("numberRows", |row| {
        let place = |card: &Value| {
            let bounds = &card[1];
            (str(&card[0]).to_owned(), (float(&bounds[0]), float(&bounds[1]), float(&bounds[2]), float(&bounds[3])))
        };
        let bounds = list(&row[1]).iter().map(place).collect();
        vec![pair(number_key_rows(list(&row[0]).iter().map(object), &bounds, point(&row[2])), &row[3])]
    });
    each("wheels", |row| {
        let mut state = WheelState::default();
        let event = |event: &Value| {
            let step = copy_wheel_step(&mut state, float(&event[0]), float(&event[1]), row[0] == true);
            pair(json!([event[0], event[1], step, hex(state.at), hex(state.sum), state.is_armed]), event)
        };
        list(&row[1]).iter().map(event).collect()
    });
}

#[test]
fn texts() {
    let measure = |text: &str| text.chars().map(|char| if char > '\u{2000}' { 2.0 } else { 1.0 }).sum();
    each("texts", |row| {
        let text = str(&row[0]);
        let mut results = vec![
            pair(card_title(text), &row[1]),
            pair(tooltip_path_text(text), &row[2]),
            pair(tooltip_note_text(text), &row[3]),
            pair(short_home_path(text, "/home/u"), &row[4]),
        ];
        let cuts = list(&row[5]).iter();
        results.extend(cuts.map(|cut| pair(ellipsis_cut(text, whole(&cut[0]).into(), measure), &cut[1])));
        results
    });
    each("durations", |row| {
        let seconds = row[0].as_i64().unwrap();
        vec![
            pair(duration_text(seconds, false), &row[1]),
            pair(duration_text(seconds, true), &row[2]),
            pair(spoken_duration(seconds, false), &row[3]),
            pair(spoken_duration(seconds, true), &row[4]),
            pair(limit_text(seconds), &row[5]),
            pair(spoken_limit(seconds), &row[6]),
        ]
    });
    each("lefts", |row| {
        let left = float(&row[0]);
        vec![
            pair(mute_left_text(NOW + left, NOW, false), &row[1]),
            pair(mute_left_text(NOW + left, NOW, true), &row[2]),
            pair(short_age(NOW - left, NOW), &row[3]),
            pair(short_age(NOW + left, NOW), &row[4]),
        ]
    });
    each("addresses", |row| vec![pair(outcome(local_base_url(str(&row[0]))), &row[1])]);
    each("queries", |row| {
        let (text, app) = provider_query(str(&row[0]));
        vec![pair(json!([text, app.unwrap_or("all")]), &row[1])]
    });
}

#[test]
fn profile_forms() {
    let body = |form: &Value, platform: Platform| {
        let text = |key: &str| form[key].as_str().unwrap_or("");
        let form = SourceForm {
            provider: text("provider"),
            name: text("name"),
            data_dir: text("data_dir"),
            launcher: text("launcher"),
            enabled: form["enabled"] == true,
            identity: text("identity"),
            projects_dir: text("projects_dir"),
            color: form["color"].as_str(),
            show_marker: form["show_marker"].as_bool(),
            remote_claude: form["remote_claude"].as_str(),
        };
        let home = |name: &str| match name {
            _ if platform.is_windows() => Some(format!("C:\\Users\\{}", if name.is_empty() { "u" } else { name })),
            "" => Some("/home/u".into()),
            "root" => Some("/root".into()),
            _ => None,
        };
        outcome(source_form_body(&form, platform, home))
    };
    each("forms", |row| vec![pair(body(&row[0], Platform::Linux), &row[1])]);
    each("windowsForms", |row| vec![pair(body(&row[0], Platform::Windows), &row[1])]);
    each("revisions", |row| vec![pair(json!(source_revision(&row[0])), &row[1])]);
    each("editValues", |row| vec![pair(source_edit_values(object(&row[0])).to_vec(), &row[1])]);
    each("intervals", |row| vec![pair(refresh_interval(object(&row[0])), &row[1])]);
}
