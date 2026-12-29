//! The card logic against `fixtures/board-cards.json`, which `fixtures/make-board-cards.py` made with ASB 1.26.0.

use std::collections::{BTreeSet, HashMap, HashSet};
#[cfg(unix)]
use std::path::Path;
use std::sync::LazyLock;

use asb_board::logic::cards::address::local_base_url;
use asb_board::logic::cards::bridge::{
    bridge_action, bridge_detail, bridge_self_apps, bridge_state, bridge_state_line, bridge_valid, machine_bridge_line,
    profile_subtitle,
};
use asb_board::logic::cards::copy::*;
use asb_board::logic::cards::ellipsis::{card_title, ellipsis_cut};
use asb_board::logic::cards::motion::{
    CardMotion, column_moves, glide_epsilon, motion_offsets, number_key, number_key_rows, panel_place, popover_shift,
};
use asb_board::logic::cards::source_form::{
    REMOTE_CLAUDE, SourceForm, source_edit_values, source_form_body, source_revision,
};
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
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-cards.json");
    let file = std::env::var("ASB_BOARD_CARDS").unwrap_or_else(|_| default.into());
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

fn tone((color, alpha): &Tone) -> Value {
    json!([color, hex(*alpha)])
}

/// `{"ok": value}` or `{"error": text}`
fn outcome<T: Into<Value>>(result: Result<T, impl ToString>) -> Value {
    result.map_or_else(|error| json!({ "error": error.to_string() }), |value| json!({ "ok": value.into() }))
}

/// `{"ok": value}`, or `{"raises": line}` for an error that the baseline does not catch
fn uncaught(result: Result<Value, String>) -> Value {
    result.map_or_else(|line| json!({ "raises": line }), |value| json!({ "ok": value }))
}

/// `null` for no text
fn or_null(text: &Value) -> Option<&str> {
    text.as_str().filter(|text| !text.is_empty())
}

fn checksum(text: &str) -> Value {
    let step = |sum: u64, byte| (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    format!("{:016x}", text.bytes().fold(0xcbf2_9ce4_8422_2325, step)).into()
}

fn theme_of(value: &Value) -> ThemeColors {
    let color = |key: &str| str(&value[key]).to_owned();
    ThemeColors {
        background: color("background"),
        text: color("text"),
        accent: color("accent"),
        muted: color("muted"),
        divider: color("divider"),
    }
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
fn themes() {
    each("themes", |row| {
        let colors = theme_of(&row[0]);
        let highlight = highlight_color(&colors);
        let tones = |custom| {
            let (title, state) = quiet_tones(&colors, &highlight, custom);
            json!([tone(&title), tone(&state)])
        };
        let panel = |surface| {
            let RowPanelColors { surface, edge, muted, separator, floor, dot } =
                row_panel_colors(&colors, &colors.muted, surface);
            json!({ "surface": surface, "edge": edge, "muted": muted, "separator": separator, "floor": tone(&floor), "dot": dot })
        };
        let (fill, edge, pressed) = number_badge_colors(&colors);
        let gnome = |success| palette_payload(&Palette::Gnome { colors: &colors, success, warning: None });
        vec![
            pair(highlight.clone(), &row[2]),
            pair(tones(false), &row[3]),
            pair(tones(true), &row[4]),
            pair(tone(&limited_color(&colors)), &row[5]),
            pair(panel(None), &row[6]),
            pair(panel(row[1].as_str()), &row[7]),
            pair(json!([fill, edge, pressed]), &row[8]),
            pair(palette_payload(&Palette::Custom(&colors)), &row[9]),
            pair(gnome(None), &row[10]),
            pair(gnome(Some("#26a269")), &row[11]),
        ]
    });
    each("validateTheme", |row| {
        vec![pair(outcome(validate_theme(&row[0]).map(|colors| Value::from(colors.to_map()))), &row[1])]
    });
}

#[test]
fn zoom() {
    each("zoomed", |row| {
        let zoom = whole(&row[1]);
        vec![pair(zoomed(float(&row[0]), zoom), &row[2]), pair(corner_reserve(zoom), &row[3])]
    });
    each("zoomSteps", |row| vec![pair(zoom_step(whole(&row[0]), whole(&row[1])), &row[2])]);
    each("zoomWheel", |row| {
        let (steps, total) = zoom_wheel_step(float(&row[0]), float(&row[1]), row[2] == true);
        vec![pair(steps, &row[3]), pair(hex(total), &row[4])]
    });
    each("zoomCss", |row| vec![pair(zoom_css(str(&row[0]), whole(&row[1])), &row[2])]);
    // The CSS of the board window, for each zoom
    each("boardCss", |row| {
        let css = str(&row[0]);
        list(&row[1]).iter().map(|sum| pair(checksum(&zoom_css(css, whole(&sum[0]))), &sum[1])).collect()
    });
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
fn message_light() {
    each("curves", |row| {
        let (start, end) = (point(&row[0]), point(&row[1]));
        let control = message_control(start, end);
        let place = bezier_point(start, control, end, float(&row[2]));
        vec![
            pair(json!([hex(control.0), hex(control.1)]), &row[3]),
            pair(json!([hex(place.0), hex(place.1)]), &row[4]),
            pair(hex(message_duration(float(&row[5]))), &row[6]),
        ]
    });
    each("tails", |row| {
        let t = float(&row[0]);
        let segments = message_tail(t).into_iter();
        let segments = segments.map(|part| json!([hex(part.from), hex(part.to), hex(part.width), hex(part.alpha)]));
        vec![pair(hex(ease_in_out_cubic(t)), &row[1]), pair(segments.collect::<Vec<_>>(), &row[2])]
    });
    each("marks", |row| {
        let x = float(&row[0]);
        let edge = message_edge(x, float(&row[1]), float(&row[2]));
        vec![pair(hex(edge), &row[3]), pair(hex(edge_alpha(x)), &row[4])]
    });
    each("messages", |row| {
        let key = |value: &Value| MessageKey::new(str(&value[0]), str(&value[1]), py::float_of(&value[2]).unwrap());
        let shown = |key: &MessageKey| json!([key.source, key.target, hex(key.at_ms())]);
        let keys = |value: &Value| list(value).iter().map(key).collect::<Vec<_>>();
        let seen: Option<HashSet<MessageKey>> = row[1].is_array().then(|| keys(&row[1]).into_iter().collect());
        let visible: Vec<&str> = list(&row[2]).iter().map(str).collect();
        let room = whole(&row[3]) as usize;
        let (play, kept) = new_messages(Some(&row[0]), seen.as_ref(), |id| visible.contains(&id), NOW, room);
        let mut kept: Vec<MessageKey> = kept.into_iter().collect();
        kept.sort_by(|a, b| (&a.source, &a.target).cmp(&(&b.source, &b.target)).then(a.at_ms().total_cmp(&b.at_ms())));
        let all = |keys: &[MessageKey]| keys.iter().map(shown).collect::<Vec<_>>();
        vec![(all(&play).into(), all(&keys(&row[4])).into()), (all(&kept).into(), all(&keys(&row[5])).into())]
    });
}

fn pet_file() -> Value {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/pets/pets.json");
    py::json_loads(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn runs(runs: &[PetRun]) -> Value {
    let run = |run: &PetRun| json!([run.color, count(run.x), count(run.y), count(run.width)]);
    runs.iter().map(run).collect::<Vec<_>>().into()
}

/// A number of a pet: a whole one has no point.
fn count(value: f64) -> Value {
    if value.fract() == 0.0 { json!(value as i64) } else { json!(value) }
}

/// The bits of a number, also of one that is not finite
fn number_hex(value: f64) -> Value {
    if value.is_nan() { "nan".into() } else { hex(value) }
}

fn sprite(sprite: &PetSprite) -> [Value; 2] {
    let envelope =
        sprite.envelope.as_ref().map(|places| places.each_ref().map(|(x, y)| [count(x.value()), count(y.value())]));
    [sprite.runs.each_ref().map(|side| runs(side)).to_vec().into(), json!(envelope)]
}

/// The pets file with another value at a path
fn changed(data: &Value, path: &Value, value: &Value) -> Value {
    let mut data = data.clone();
    let (last, path) = list(path).split_last().unwrap();
    let place = path.iter().fold(&mut data, |value, key| value.get_mut(str(key)).unwrap());
    match (last.as_u64(), value) {
        (Some(index), value) => place[index as usize] = value.clone(),
        (None, Value::String(text)) if text == "\0gone" => {
            place.as_object_mut().unwrap().remove(str(last));
        }
        (None, value) => place[str(last)] = value.clone(),
    }
    data
}

fn pet_end(value: &Value) -> PetEnd {
    let (x, y, floor) = triple(value);
    PetEnd { x, y, floor }
}

#[test]
fn pet_sprites() {
    let data = pet_file();
    let pets = parse_pets(&data).unwrap();
    each("petSprites", |row| {
        let name = str(&row[0]);
        let Some(pet) = pets.pet(name) else {
            assert_eq!(name, "envelope");
            return vec![pair(checksum(&py::json_dumps(&runs(&pets.envelope))), &row[1])];
        };
        let frames = PET_FRAMES.iter().zip(&pet.frames).map(|(name, frame)| {
            let [runs, envelope] = sprite(frame);
            json!([name, runs, envelope])
        });
        let anchor = [count(pet.anchor.0.value()), count(pet.anchor.1.value())];
        let all = json!([
            count(pet.width),
            count(pet.height),
            anchor,
            pet.mirror,
            pet.walk_fps as i64,
            count(pet.reach.value()),
            frames.collect::<Vec<_>>()
        ]);
        vec![pair(checksum(&py::json_dumps(&all)), &row[1])]
    });
    each("petErrors", |row| {
        let data = changed(&data, &row[0], &row[1]);
        let sum = |pets: Pets| {
            let toss = PetFrame::Toss as usize;
            let pet = |(name, pet): (&&str, &Pet)| {
                let [runs, envelope] = sprite(&pet.frames[toss]);
                json!([name, count(pet.reach.value()), runs, envelope])
            };
            checksum(&py::json_dumps(&PETS[1..].iter().zip(&pets.pets).map(pet).collect::<Vec<_>>().into()))
        };
        vec![pair(outcome(parse_pets(&data).map(sum)), &row[2])]
    });
    // Sizes that are no integers above zero, and integers of any size
    each("petSizes", |row| {
        let mut data = data.clone();
        let pet = &mut data["pets"][str(&row[0])];
        for (key, value) in object(&row[1]) {
            pet[key] = value.clone();
        }
        for frame in PET_FRAMES {
            pet["frames"][frame] = row[2].clone();
        }
        let shown = |pets: Pets| {
            let pet = pets.pet(str(&row[0])).unwrap();
            let run = |run: &PetRun| json!([run.color, number_hex(run.x), number_hex(run.y), number_hex(run.width)]);
            let stand = &pet.frames[PetFrame::Stand as usize];
            let runs = stand.runs.each_ref().map(|side| side.iter().map(run).collect::<Vec<_>>());
            let places = stand
                .envelope
                .as_ref()
                .map(|places| places.each_ref().map(|(x, y)| [number_hex(x.value()), number_hex(y.value())]));
            json!([number_hex(pet.width), number_hex(pet.height), number_hex(pet.reach.value()), runs, places])
        };
        let result = match parse_pets(&data) {
            Err(LayoutError::Uncaught(line)) => json!({ "raises": line }),
            result => outcome(result.map(shown)),
        };
        vec![pair(result, &row[3])]
    });
}

#[test]
fn pet_flights() {
    let pets = parse_pets(&pet_file()).unwrap();
    let end = pet_end;
    each("petFlights", |row| {
        let pet = pets.pet(str(&row[0])).unwrap();
        let scale = f64::from(whole(&row[1]));
        let sender = end(&row[2]);
        let plan = pet_plan(pet, scale, sender, end(&row[3])).unwrap();
        let phases = plan.phases.iter();
        let phases =
            phases.map(|(name, start, end)| json!([format!("{name:?}").to_lowercase(), hex(*start), hex(*end)]));
        let mut results = vec![
            pair(hex(plan.direction), &row[4]),
            pair(plan.is_same_row, &row[5]),
            pair(phases.collect::<Vec<_>>(), &row[6]),
            pair(hex(plan.arrival), &row[7]),
            pair(hex(plan.end), &row[8]),
        ];
        for sample in list(&row[9]) {
            let (t, receiver) = (float(&sample[0]), end(&sample[1]));
            let pose = pet_pose(pet, scale, &plan, t, sender, receiver).unwrap().map(|pose| {
                let PetPose { frame, x, y, face, clip } = pose;
                let place = pet_box(pet, scale, frame, x, y, face).unwrap();
                let side = usize::from(place.is_flipped);
                assert_eq!(place.runs, pet.frames[frame as usize].runs[side]);
                let frame = PET_FRAMES[frame as usize];
                json!([frame, hex(x), hex(y), hex(face), clip.map(hex), place.left, place.top, place.is_flipped])
            });
            let particles = pet_particles(pet, scale, &plan, t, sender, receiver).unwrap().into_iter();
            let particles = particles.map(|particle| json!([particle.x, particle.y, hex(particle.alpha)]));
            let tints = pet_tints(&plan, t).into_iter().map(|(index, alpha)| json!([index, hex(alpha)]));
            results.extend([
                pair(json!(pose), &sample[2]),
                pair(uncaught(pet_envelope(pet, scale, &plan, t, receiver).map(|place| json!(place))), &sample[3]),
                pair(particles.collect::<Vec<_>>(), &sample[4]),
                pair(tints.collect::<Vec<_>>(), &sample[5]),
            ]);
        }
        results
    });
    // A damaged file that both parsers accept
    each("petEmptyTosses", |row| {
        let mut data = pet_file();
        data["pets"][str(&row[0])]["frames"]["toss"]["envelope"] = Value::Null;
        let pets = parse_pets(&data).unwrap();
        let pet = pets.pet(str(&row[0])).unwrap();
        let plan = pet_plan(pet, 1.0, end(&row[1]), end(&row[2])).unwrap();
        let sample = |sample: &Value| {
            let place = pet_envelope(pet, 1.0, &plan, float(&sample[0]), end(&row[2]));
            pair(uncaught(place.map(|place| json!(place))), &sample[1])
        };
        list(&row[3]).iter().map(sample).collect()
    });
    // Numbers that a float, or a place of GTK, cannot hold
    each("petLimits", |row| {
        let pets = parse_pets(&changed(&pet_file(), &row[0], &row[1])).unwrap();
        let pet = pets.pet(str(&row[0][1])).unwrap();
        let (scale, sender, receiver) = (f64::from(whole(&row[2])), end(&row[3]), end(&row[4]));
        let plan = match pet_plan(pet, scale, sender, receiver) {
            Ok(plan) => plan,
            Err(line) => {
                assert_eq!(pet_stop(pet, scale, receiver.x, 1.0), Err(line.clone()));
                return vec![pair(line, &row[5])];
            }
        };
        let mut results = vec![pair(Value::Null, &row[5])];
        for sample in list(&row[6]) {
            let t = float(&sample[0]);
            let pose = pet_pose(pet, scale, &plan, t, sender, receiver).map(Option::unwrap);
            let place = pose.as_ref().ok().map(|pose| {
                let place = pet_box(pet, scale, pose.frame, pose.x, pose.y, pose.face);
                uncaught(place.map(|place| json!([place.left, place.top, place.is_flipped])))
            });
            let pose = match pose {
                Ok(pose) => json!([PET_FRAMES[pose.frame as usize], hex(pose.x), hex(pose.y)]),
                Err(line) => json!({ "raises": line }),
            };
            let envelope = pet_envelope(pet, scale, &plan, t, receiver).map(|place| json!(place));
            let dot = |dot: PetParticle| json!([dot.x, dot.y, hex(dot.alpha)]);
            let particles = pet_particles(pet, scale, &plan, t, sender, receiver);
            let particles = particles.map(|dots| Value::from(dots.into_iter().map(dot).collect::<Vec<_>>()));
            results.extend([
                pair(pose, &sample[1]),
                pair(json!(place), &sample[2]),
                pair(uncaught(envelope), &sample[3]),
                pair(uncaught(particles.map(|dots| checksum(&py::json_dumps(&dots)))), &sample[4]),
            ]);
        }
        results
    });
    each("petNumbers", |row| {
        let value = float(&row[0]);
        let pose = pet_tile_pose(value).map(|(frame, y)| json!([PET_FRAMES[frame as usize], hex(y)]));
        vec![
            pair(pet_round(value).unwrap() as i64, &row[1]),
            pair(hex(pet_walk_ms(value)), &row[2]),
            pair(json!(pose), &row[3]),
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

/// The characters that a cut keeps with the one before them
#[test]
fn marks_in_cuts() {
    let mut marks: Vec<[u32; 2]> = Vec::new();
    for char in '\0'..=char::MAX {
        if ellipsis_cut(&format!("a{char}bc"), 2.0, |text| text.chars().count() as f64) == "…" {
            match marks.last_mut() {
                Some(last) if last[1] + 1 == u32::from(char) => last[1] = char.into(),
                _ => marks.push([char.into(); 2]),
            }
        }
    }
    assert_eq!(json!(marks), VALUES["marksInCuts"]);
}

#[test]
fn folders() {
    // On Windows a home folder is a Windows path.
    #[cfg(not(windows))]
    each("homePaths", |row| vec![pair(short_home_path(str(&row[1]), str(&row[0])), &row[2])]);
    for (table, platform) in [("configFolders", Platform::Linux), ("windowsConfigFolders", Platform::Windows)] {
        each(table, |row| {
            let env = |name: &str| object(&row[0]).get(name).map(|value| str(value).into());
            vec![pair(config_dir(env, platform, str(&row[1]).as_ref()).to_str(), &row[2])]
        });
    }
}

#[cfg(unix)]
#[test]
fn folders_that_are_not_utf_8() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    each("configFolderBytes", |row| {
        let env = |name: &str| {
            assert_eq!(name, "XDG_CONFIG_HOME");
            row[0].is_string().then(|| std::ffi::OsString::from_vec(content(&row[0])))
        };
        let home = std::ffi::OsString::from_vec(content(&row[1]));
        let folder = config_dir(env, Platform::Linux, home.as_ref());
        let error = LayoutError::of_file(&std::io::Error::from_raw_os_error(libc::EACCES), &folder);
        vec![pair(folder.as_os_str().as_bytes().to_vec(), &json!(content(&row[2]))), pair(error.to_string(), &row[3])]
    });
}

#[test]
fn first_cards() {
    each("firstCards", |row| {
        let [ticks_per_second, boot_ns, board_ns] = [1, 2, 3].map(|index| row[index].as_i64().unwrap());
        let stat = Some(str(&row[0]));
        let ms = first_cards_ms(StartClocks { stat, ticks_per_second, boot_ns: Some(boot_ns), board_ns });
        vec![pair(format!("ASB board: first cards {ms} ms after start\n"), &row[4])]
    });
}

#[test]
fn bridge() {
    each("bridgeApps", |row| {
        let app = object(&row[0]);
        let state = bridge_state(app.get("state").and_then(Value::as_str).unwrap_or(""));
        vec![
            pair(bridge_state_line(app), &row[1]),
            pair(json!(bridge_detail(app)), &json!(or_null(&row[2]))),
            pair(json!(bridge_action(app)), &json!(or_null(&row[3]))),
            pair(json!([state.text, state.icon, state.css_class]), &row[4]),
        ]
    });
    each("bridgeMachines", |row| vec![pair(json!({ "ok": machine_bridge_line(object(&row[0])) }), &row[1])]);
    each("bridgeReplies", |row| {
        let is_valid = bridge_valid(&row[0]);
        let apps = is_valid.then(|| {
            let mut apps: Vec<_> = bridge_self_apps(&row[0]).into_iter().collect();
            apps.sort_by_key(|(id, _)| *id);
            apps.into_iter().map(|(id, app)| json!([id, app["label"]])).collect::<Vec<_>>()
        });
        vec![pair(is_valid, &row[1]), pair(json!(apps), &row[2])]
    });
    each("profileTitles", |row| vec![pair(profile_subtitle(object(&row[0])), &row[1])]);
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

#[test]
fn choices() {
    each("choices", |row| {
        let name = str(&row[1]);
        let is_mute = row[0] == "mute";
        let choices: &[TimeChoice] = if is_mute { &MUTE_CHOICES } else { &DRAWER_CHOICES };
        let choice = time_choice(choices, name);
        vec![
            pair(choice.word, &row[2]),
            pair(choice.tip, &row[3]),
            pair(json!(is_mute.then(|| mute_done(name))), &row[4]),
            pair(mute_body(choices, name), &row[5]),
            pair(mute_step(choices, name, 1), &row[6]),
            pair(mute_step(choices, name, -1), &row[7]),
            pair(mute_step(choices, name, 9), &row[8]),
        ]
    });
    let kinds = COPY_KINDS.map(|kind| json!([kind.name, kind.word, kind.done, kind.icon, kind.object, kind.caption]));
    assert_eq!(json!(kinds), VALUES["copyKinds"]);
    assert_eq!(json!(REMOTE_CLAUDE.map(|choice| [choice.name, choice.title, choice.note])), VALUES["remoteClaude"]);
}

#[cfg(unix)]
fn mark_name(mark: Option<RowMark>) -> Value {
    json!(mark.map(|mark| format!("{mark:?}").to_lowercase()))
}

#[cfg(unix)]
fn tooltip(model: &TooltipModel) -> Value {
    json!({
        "path": model.path, "full_path": model.full_path, "title": model.title, "state": model.state,
        "state_text": model.state_text, "app": model.app, "app_color": model.app_color,
        "indicator": mark_name(model.indicator), "note": model.note, "flags": model.flags, "error": model.error,
        "reason": model.reason, "source": model.source, "limit": model.limit, "background": model.background,
        "description": tooltip_description(model),
    })
}

#[cfg(unix)]
fn copy(result: Result<String, String>) -> Value {
    match result {
        Ok(text) => json!([text, null]),
        Err(error) => json!([null, error]),
    }
}

/// Each result of the functions for one card, with the names of the table
#[cfg(unix)]
fn card(row: &Row) -> Vec<(&'static str, Value)> {
    let actions = row_menu_actions(row, NOW).into_iter().map(|action| json!([action.title, action.name]));
    let controls = row_panel_controls(row, NOW).0.into_iter();
    let controls = controls.map(|control| json!([control.slot, control.name, control.title, control.icon]));
    let counts = background_counts(row).into_iter().map(|item| json!([item.kind, item.count, item.words]));
    let signature = attention_signature(row).to_vec();
    vec![
        ("mark", mark_name(attention_indicator(row, false))),
        ("drawerMark", mark_name(attention_indicator(row, true))),
        ("showsAction", shows_action(row).into()),
        ("drawerOffer", drawer_offer(row).into()),
        ("waitNote", question_wait_note(row).into()),
        ("quiet", quiet_card(row).into()),
        ("word", state_word(row).into()),
        ("actions", actions.collect::<Vec<_>>().into()),
        ("controls", controls.collect::<Vec<_>>().into()),
        ("muted", mute_active(row, NOW).into()),
        ("muteFlag", mute_flag_text(row, NOW).into()),
        ("muteTip", mute_button_tip(row, "1h", NOW).into()),
        ("muteEnd", (mute_until_ms(row).unwrap_or(0.0) as i64).into()),
        ("drawerEnd", (drawer_until_ms(row).unwrap_or(0.0) as i64).into()),
        ("drawerCaption", drawer_caption_text(row, NOW).into()),
        ("working", working_duration(row, NOW).into()),
        ("limit", limit_left(row, NOW).into()),
        ("wait", hex(clock_wait([row], NOW))),
        ("meta", row_meta(row, NOW).into()),
        ("viewOnly", is_view_only(row).into()),
        ("where", json!(row_where(row))),
        ("background", json!([counts.collect::<Vec<_>>(), background_sentence(row)])),
        ("noOpen", no_open_title(row).into()),
        ("tone", json!(view_only_tone(row))),
        ("opens", can_open_row(row).into()),
        ("dot", json!(source_marker_color(row))),
        ("absolute", copy(card_copy(row, "absolute"))),
        ("name", copy(card_copy(row, "name"))),
        ("profile", row_profile_key(row).into()),
        ("signature", checksum(&py::json_dumps(&signature.into()))),
        ("tooltip", tooltip(&tooltip_model(row, NOW, "/home/u", "", false, true))),
        ("drawerTooltip", tooltip(&tooltip_model(row, NOW, "/home/u", "Cannot open.", true, false))),
    ]
}

/// The cards and the clock times in each locale. A locale that the system does not have is left out.
#[cfg(unix)]
#[test]
fn cards_in_each_locale() {
    let Some(()) = super::in_own_process("cards::oracle::cards_in_each_locale", &[("TZ", "America/New_York")]) else {
        return;
    };
    let mut found = BTreeSet::new();
    each("rows", |row| {
        if !super::set_locale(str(&row[0])) {
            return Vec::new();
        }
        found.insert(str(&row[0]).to_owned());
        let wanted = object(&row[2]);
        let results = card(object(&row[1]));
        assert_eq!(results.len(), wanted.len());
        // Python raises an error for a row that the engine cannot send.
        let is_checked = |(name, _): &(&str, Value)| wanted[*name].get("raises").is_none();
        results
            .into_iter()
            .filter(is_checked)
            .map(|(name, got)| (json!([name, got]), json!([name, wanted[name]])))
            .collect()
    });
    each("clocks", |row| {
        if !super::set_locale(str(&row[0])) {
            return Vec::new();
        }
        let ms = float(&row[1]);
        vec![
            pair(local_clock_text(ms), &row[2]),
            pair(local_end_text(ms, NOW), &row[3]),
            pair(json!(MUTE_CHOICES.map(|choice| mute_end_text(choice.name, ms))), &row[4]),
        ]
    });
    assert!(found.contains("C"), "{found:?}");
    eprintln!("locales: {found:?}");
}

#[test]
fn clock_waits() {
    each("waits", |row| vec![pair(hex(clock_wait(list(&row[0]).iter().map(object), NOW)), &row[1])]);
}

#[test]
fn boards() {
    each("boards", |row| {
        let (dashboard, chosen) = (object(&row[0]), &row[1]);
        let texts = |key: &str| list(&chosen[key]).iter().map(|text| str(text).to_owned()).collect::<BTreeSet<_>>();
        let states = texts("state");
        let filter = BoardFilter {
            query: str(&chosen["query"]).into(),
            apps: [str(&chosen["app"]).to_owned()].into_iter().filter(|app| app != "all").collect(),
            states: STATES.into_iter().filter(|state| states.contains(*state)).collect(),
            archived: chosen["archived"] == true,
            pending_only: chosen["pending_only"] == true,
            drawer_only: chosen["drawer_only"] == true,
            profiles: texts("profiles"),
        };
        let rows = filtered_rows(dashboard, &filter);
        let (limit, show_all) = (whole(&row[3]) as usize, row[4] == true);
        let limited = limit_rows(rows.clone(), limit, show_all);
        let more = limited.last().filter(|row| row["id"] == MORE_ID).cloned();
        let model = filter_profiles(dashboard);
        let machines = model.iter().map(|machine| {
            let app = |app: &AppProfiles| {
                let profile =
                    |profile: &Profile| json!({ "key": profile.key, "label": profile.label, "color": profile.color });
                json!({ "provider": app.provider, "profiles": app.profiles.iter().map(profile).collect::<Vec<_>>() })
            };
            let apps = machine.apps.iter().map(app).collect::<Vec<_>>();
            json!({ "machine": machine.machine, "machineName": machine.machine_name, "apps": apps })
        });
        let chips = filter_chips(&filter, &model, show_all.then_some(limit)).into_iter();
        let chips = chips.map(|chip| json!([chip.key, chip.label, chip.detail, chip.color]));
        vec![
            pair(rows.iter().map(|row| row["id"].clone()).collect::<Vec<_>>(), &row[2]),
            pair(limited.iter().map(|row| row["id"].clone()).collect::<Vec<_>>(), &row[5]),
            pair(json!(more), &row[6]),
            pair(machines.collect::<Vec<_>>(), &row[7]),
            pair(chips.collect::<Vec<_>>(), &row[8]),
        ]
    });
}

/// The bytes of a file in the table: a text of one character for each byte, or its parts, each with its count.
#[cfg(unix)]
fn content(value: &Value) -> Vec<u8> {
    match value.as_str() {
        Some(text) => text.chars().map(|char| u32::from(char) as u8).collect(),
        None => {
            list(value).iter().flat_map(|part| str(&part[0]).repeat(whole(&part[1]) as usize).into_bytes()).collect()
        }
    }
}

#[cfg(unix)]
fn layout_of(options: &Value) -> BoardLayout {
    fn leak(value: &Value) -> &'static str {
        str(value).to_owned().leak()
    }
    BoardLayout {
        column_width: whole(&options["columnWidth"]),
        view: if options["view"] == "comfortable" { BoardView::Comfortable } else { BoardView::Compact },
        card_limit: whole(&options["cardLimit"]) as usize,
        copy_kind: leak(&options["copyKind"]),
        pet: leak(&options["pet"]),
        mute_for: leak(&options["muteFor"]),
        drawer_for: leak(&options["drawerFor"]),
        zoom: whole(&options["zoom"]),
        background_counts: options["backgroundCounts"] == true,
        sounds: options["sounds"] == true,
        folded_machines: list(&options["foldedMachines"]).iter().map(|id| str(id).to_owned()).collect(),
    }
}

#[cfg(unix)]
fn options_of(layout: &BoardLayout) -> Value {
    json!({
        "columnWidth": layout.column_width, "view": layout.view.name(), "cardLimit": layout.card_limit,
        "copyKind": layout.copy_kind, "pet": layout.pet, "muteFor": layout.mute_for, "drawerFor": layout.drawer_for,
        "zoom": layout.zoom, "backgroundCounts": layout.background_counts, "sounds": layout.sounds,
        // The table has U+FFFD for a lone surrogate.
        "foldedMachines": py::json_loads(&py::json_dumps_lossless(&json!(layout.folded_machines))).unwrap(),
    })
}

/// In its own process, because the encoding of a file is the one of the locale.
#[cfg(unix)]
#[test]
fn files() {
    let Some(()) = super::in_own_process("cards::oracle::files", &[]) else { return };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("file.json");
    each("layoutFiles", |row| {
        std::fs::write(&path, content(&row[0])).unwrap();
        vec![pair(outcome(read_layout(&path).map(|layout| options_of(&layout))), &row[1])]
    });
    each("layoutTrips", |row| {
        std::fs::write(&path, content(&row[0])).unwrap();
        let layout = read_layout(&path).unwrap();
        write_layout(&path, &BoardLayout { column_width: 300, ..layout.clone() }).unwrap();
        vec![pair(layout.folded_machines.len(), &row[1]), pair(std::fs::read(&path).unwrap(), &json!(content(&row[2])))]
    });
    each("petFiles", |row| {
        std::fs::write(&path, content(&row[0])).unwrap();
        vec![pair(outcome(load_pets(&path).map(|_| Value::Null)), &row[1])]
    });
    each("themeFiles", |row| {
        std::fs::write(&path, content(&row[0])).unwrap();
        let colors = read_theme(&path).map(|colors| json!(colors.map(|colors| colors.to_map())));
        vec![pair(outcome(colors), &row[1])]
    });
    each("sizeFiles", |row| {
        std::fs::write(&path, content(&row[0])).unwrap();
        let size = |(kind, size): (&str, WindowSize)| json!([kind, size.width, size.height, size.is_maximized]);
        let sizes: Vec<_> = read_window_sizes(&path).into_iter().map(size).collect();
        let save = &row[2];
        let size = WindowSize { width: whole(&save[1]), height: whole(&save[2]), is_maximized: save[3] == true };
        write_window_size(&path, str(&save[0]), size).unwrap();
        vec![pair(json!({ "ok": sizes }), &row[1]), pair(std::fs::read(&path).unwrap(), &json!(content(&row[3])))]
    });
    each("layoutSaves", |row| {
        let _ = std::fs::remove_file(&path);
        let layout = layout_of(&row[0]);
        let result = if row[1] == true { reset_layout_width(&path, &layout) } else { write_layout(&path, &layout) };
        let error = result.err().map(|error| error.to_string());
        vec![pair(json!(error), &row[2]), pair(json!(std::fs::read_to_string(&path).ok()), &row[3])]
    });
    each("themeSaves", |row| {
        write_theme(&path, Some(&theme_of(&row[0]))).unwrap();
        vec![pair(std::fs::read_to_string(&path).unwrap(), &row[1])]
    });
    // No temporary file stays.
    assert_eq!(asb_core::folder::read_dir_sorted(folder.path()).unwrap(), ["file.json"]);
}

/// The texts of the system errors
#[cfg(unix)]
#[test]
fn file_faults() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let Some(()) = super::in_own_process("cards::oracle::file_faults", &[]) else { return };
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    let set_mode = |name: &str, mode| fs::set_permissions(root.join(name), fs::Permissions::from_mode(mode)).unwrap();
    fs::create_dir(root.join("a-folder")).unwrap();
    fs::write(root.join("a-folder/x"), "").unwrap();
    fs::write(root.join("a-file"), "{}").unwrap();
    symlink("loop", root.join("loop")).unwrap();
    fs::create_dir(root.join("locked")).unwrap();
    fs::write(root.join("locked/x"), "{}").unwrap();
    set_mode("locked/x", 0);
    // The rights stop no superuser.
    let has_rights = fs::read(root.join("locked/x")).is_ok();
    fs::create_dir(root.join("read-only")).unwrap();
    set_mode("read-only", 0o500);
    std::env::set_current_dir(root).unwrap();
    let empty = json!({});
    each("faults", |row| {
        let name = str(&row[0]);
        let is_locked = name.contains("locked") || name.contains("read-only");
        if is_locked && has_rights {
            return Vec::new();
        }
        let read = |file: &str| read_layout(&root.join(file)).err();
        let write = |file: &str| write_config(&root.join(file), Some(&empty)).err();
        let error = match name {
            "read a folder" => read("a-folder"),
            "read in a file" => read("a-file/x"),
            "read a loop" => read("loop"),
            "read a long name" => read(&"x".repeat(300)),
            "delete a folder" => write_theme(&root.join("a-folder"), None).err(),
            "write in a file" => write("a-file/new/x"),
            "write in a new folder in a file" => write("a-file/x"),
            "read a locked file" => read_theme(&root.join("locked/x")).err(),
            "delete in a locked folder" => {
                set_mode("locked", 0o500);
                write_theme(&root.join("locked/x"), None).err()
            }
            "make a folder in a locked folder" => write("locked/it's/x"),
            "read in a locked folder" => {
                set_mode("locked", 0);
                read_theme(&root.join("locked/x")).err()
            }
            // Here the path can be relative.
            name => {
                let file = name.strip_prefix("write over ").map(str::to_owned);
                let file = file.unwrap_or_else(|| format!("{}/x", name.strip_prefix("write in ").unwrap()));
                write_config(Path::new(&file.replace("<folder>", root.to_str().unwrap())), Some(&empty)).err()
            }
        };
        let text = error.map_or(String::new(), |error| error.to_string());
        let mut parts = text.split(".asb-");
        let first = parts.next().unwrap().to_owned();
        let text = parts.fold(first, |text, part| format!("{text}.asb-<name>{}", &part[8..]));
        vec![pair(text.replace(root.to_str().unwrap(), "<folder>"), &row[1])]
    });
    set_mode("read-only", 0o700);
    set_mode("locked", 0o700);
}

/// The words of the C library in the language of the user, and a folder name that is not UTF-8 (D-53)
#[cfg(unix)]
#[test]
fn file_faults_in_each_locale() {
    use std::ffi::OsStr;
    use std::fs;
    use std::io::Error;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    let Some(()) = super::in_own_process("cards::oracle::file_faults_in_each_locale", &[("LANGUAGE", "")]) else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let place = |row: &[Value]| -> PathBuf {
        let name: Vec<u8> = list(&row[2]).iter().map(|byte| whole(byte) as u8).collect();
        let place = root.path().join(format!("language-{}", row[1])).join(OsStr::from_bytes(&name));
        fs::create_dir_all(place.join("a-folder/x")).unwrap();
        fs::write(place.join("a-file"), "{}").unwrap();
        place
    };
    let fault = |row: &[Value]| {
        let file = place(row).join(str(&row[4]));
        let error = match str(&row[3]) {
            "read" => read_layout(&file).err(),
            "delete" => write_theme(&file, None).err(),
            _ => write_config(&file, Some(&json!({}))).err(),
        };
        let text = error.unwrap().to_string().replace(root.path().to_str().unwrap(), "<folder>");
        let mut parts = text.split(".asb-");
        let first = parts.next().unwrap().to_owned();
        parts.fold(first, |text, part| format!("{text}.asb-<name>{}", &part[8..]))
    };
    let english = Error::from_raw_os_error(21).to_string();
    each("localeFaults", |row| {
        let has_words =
            super::set_locale(str(&row[0])) && (row[0] == "C" || Error::from_raw_os_error(21).to_string() != english);
        if has_words { vec![pair(fault(row), &row[5])] } else { Vec::new() }
    });
    // Another charset: the text can differ, and the files are the same ones.
    for name in ["es_MX.ISO-8859-1", "zh_TW.BIG5", "ja_JP.EUC-JP"].into_iter().filter(|name| super::set_locale(name)) {
        each("localeFaults", |row| {
            assert!(fault(row).starts_with("[Errno "), "{name} {row:?}");
            let file = place(row).join("layout.json");
            write_config(&file, Some(&json!({ "version": 1, "columnWidth": 300 }))).unwrap();
            assert_eq!(fs::read(&file).unwrap(), br#"{"version": 1, "columnWidth": 300}"#);
            assert_eq!(read_layout(&file).unwrap().column_width, 300);
            write_config(&file, None).unwrap();
            assert!(!fs::exists(&file).unwrap());
            Vec::new()
        });
    }
}
