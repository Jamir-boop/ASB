//! The pets that carry a message between two cards: the sprite file, the plan of a flight, and what shows at each time.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use num_bigint::BigInt;
use num_traits::{FromPrimitive, ToPrimitive};
use serde_json::Value;

use super::colors::hex_color;
use super::curve::power;
use super::layout_file::{LayoutError, equals, number, read_file};
use super::py;

/// The pet choices of Preferences, and the words of each.
pub const PETS: [&str; 4] = ["off", "crab", "pigeon", "cat"];
pub const PET_WORDS: [&str; 4] = ["Off", "Crab", "Pigeon", "Cat"];

pub fn validate_pet(value: &Value) -> Result<&'static str, String> {
    let pet = PETS.into_iter().find(|pet| value.as_str() == Some(pet));
    pet.ok_or_else(|| "Pets must be Off, Crab, Pigeon, or Cat.".into())
}

/// The sprite file below the folder of the package
pub const PET_FILE: &str = "assets/pets/pets.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PetFrame {
    Stand,
    Walk1,
    Walk2,
    Walk3,
    Walk4,
    Crouch,
    Air,
    Air2,
    Toss,
    Release,
}

/// The names of `PetFrame` in the file
pub const PET_FRAMES: [&str; 10] =
    ["stand", "walk1", "walk2", "walk3", "walk4", "crouch", "air", "air2", "toss", "release"];

const WALK_FRAMES: [PetFrame; 4] = [PetFrame::Walk1, PetFrame::Walk2, PetFrame::Walk3, PetFrame::Walk4];

impl PetFrame {
    /// The frame of a pet that walks for this time.
    ///
    /// The error of this function and of the others here is the line of an `OverflowError` or a `ValueError` that the baseline does not catch,
    /// for a pets file with a number that is too large or not finite: the drawing of the pet ends there.
    pub fn walking(ms: f64, walk_fps: f64) -> Result<Self, String> {
        let step = floor(ms * finite(walk_fps)? / 1000.0)?;
        Ok(WALK_FRAMES[step.rem_euclid(4.0) as usize])
    }
}

/// `math.floor(value)`
fn floor(value: f64) -> Result<f64, String> {
    if value.is_nan() {
        return Err("ValueError: cannot convert float NaN to integer".into());
    }
    if value.is_infinite() {
        return Err("OverflowError: cannot convert float infinity to integer".into());
    }
    Ok(value.floor())
}

/// An `int` or a `float` of the pets file. Python counts with integers of any size.
#[derive(Clone, Debug, PartialEq)]
pub enum PetNumber {
    Int(BigInt),
    Float(f64),
}

impl PetNumber {
    /// `true` counts as 1.
    fn of(value: &Value) -> Option<Self> {
        let float = number(value)?;
        if let Some(bool) = value.as_bool() {
            return Some(Self::Int(u8::from(bool).into()));
        }
        Some(if py::is_int(value) { Self::Int(py::str_of(value).parse().ok()?) } else { Self::Float(float) })
    }

    /// An infinity stands for an integer that no float can hold.
    pub fn value(&self) -> f64 {
        self.with(0.0, 1.0)
    }

    /// `start + self * scale`; the start and the scale are integers.
    fn with(&self, start: f64, scale: f64) -> f64 {
        match self {
            Self::Int(value) => {
                let [start, scale] = [start, scale].map(|part| BigInt::from_f64(part).unwrap_or_default());
                (start + value * scale).to_f64().unwrap_or(f64::NAN)
            }
            Self::Float(value) => start + value * scale,
        }
    }

    /// `with` as a float in a sum
    fn sum(&self, start: f64, scale: f64) -> Result<f64, String> {
        let float = self.with(start, scale);
        if matches!(self, Self::Int(_)) { finite(float) } else { Ok(float) }
    }

    /// `self - other`, where the other is an integer
    fn minus(self, other: &Self) -> Result<Self, LayoutError> {
        Ok(match (self, other) {
            (Self::Int(value), Self::Int(other)) => Self::Int(value - other),
            (number, other) => Self::Float(number.value() - finite(other.value()).map_err(LayoutError::Uncaught)?),
        })
    }
}

/// An integer of the pets file as a float in a sum. An infinity stands for one that no float can hold.
fn finite(value: f64) -> Result<f64, String> {
    if value.is_finite() { Ok(value) } else { Err("OverflowError: int too large to convert to float".into()) }
}

/// A place as GTK takes it, which has only 32-bit floats.
fn drawable(value: f64) -> Result<f64, String> {
    const LIMIT: f64 = f32::MAX as f64;
    if value.abs() <= LIMIT {
        return Ok(value);
    }
    let [value, limit] = [value, LIMIT].map(py::float_text);
    Err(format!("OverflowError: {value} not in range -{limit} to {limit}"))
}

/// Pixels of one color in one row of a sprite. No color is the accent of the board.
#[derive(Clone, Debug, PartialEq)]
pub struct PetRun {
    pub color: Option<String>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
}

impl PetRun {
    fn moved(&self, x: &PetNumber, y: &PetNumber) -> Self {
        Self { x: x.with(self.x, 1.0), y: y.with(self.y, 1.0), ..self.clone() }
    }
}

/// The runs of a frame and the place of the envelope in it. The second one of each is for a pet that faces left.
#[derive(Clone, Debug, PartialEq)]
pub struct PetSprite {
    pub runs: [Vec<PetRun>; 2],
    pub envelope: Option<[(PetNumber, PetNumber); 2]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pet {
    pub width: f64,
    pub height: f64,
    /// The feet point
    pub anchor: (PetNumber, PetNumber),
    pub mirror: bool,
    pub walk_fps: f64,
    /// From the feet point to the right side, and from the left side to the feet point of a pet that faces left
    pub reach: PetNumber,
    /// In the order of `PET_FRAMES`
    pub frames: Vec<PetSprite>,
}

const ENVELOPE_WIDTH: u8 = 8;
const ENVELOPE_HEIGHT: u8 = 6;

#[derive(Clone, Debug, PartialEq)]
pub struct Pets {
    pub envelope: Vec<PetRun>,
    /// In the order of `PETS`, without `off`
    pub pets: Vec<Pet>,
}

impl Pets {
    pub fn pet(&self, name: &str) -> Option<&Pet> {
        self.pets.get(PETS.iter().position(|pet| *pet == name)?.checked_sub(1)?)
    }
}

/// `type(value).__name__`
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        _ if py::is_int(value) => "int",
        _ if py::float_of(value).is_some() => "float",
        _ => "dict",
    }
}

/// `value[key]`, or the text of the error of Python.
fn item<'a>(value: &'a Value, key: &str) -> Result<&'a Value, String> {
    match type_name(value) {
        "dict" => value.get(key).ok_or_else(|| py::repr_text(key)),
        "list" => Err("list indices must be integers or slices, not str".into()),
        "str" => Err("string indices must be integers, not 'str'".into()),
        name => Err(format!("'{name}' object is not subscriptable")),
    }
}

/// `value[key]`, with `missing` as the error for `key not in value`.
fn present_item<'a>(value: &'a Value, key: &str, missing: String) -> Result<&'a Value, String> {
    let is_present = match type_name(value) {
        "dict" => value.get(key).is_some(),
        "list" => value.as_array().is_some_and(|items| items.iter().any(|item| item.as_str() == Some(key))),
        "str" => value.as_str().is_some_and(|text| text.contains(key)),
        name => return Err(format!("argument of type '{name}' is not iterable")),
    };
    if is_present { item(value, key) } else { Err(missing) }
}

fn pet_pair(value: &Value, reason: impl FnOnce() -> String) -> Result<(PetNumber, PetNumber), String> {
    let integer = |value| PetNumber::of(value).filter(|_| py::is_int(value));
    match value.as_array().map(Vec::as_slice) {
        Some([x, y]) => integer(x).zip(integer(y)).ok_or_else(reason),
        _ => Err(reason()),
    }
}

/// A checked grid of sprite pixels with the colors of its keys
struct Grid<'a> {
    /// The value of the file: the length of each row, and any value for a grid with no rows.
    width: &'a Value,
    palette: &'a serde_json::Map<String, Value>,
    rows: Vec<Vec<char>>,
}

impl Grid<'_> {
    fn color(&self, key: char) -> Result<Option<String>, String> {
        let color = self.palette.get(key.encode_utf8(&mut [0; 4])).and_then(Value::as_str);
        color.map(|color| Some(color.to_owned())).ok_or_else(|| py::repr_text(&key.to_string()))
    }

    /// A run for each run of equal keys, row by row; in the envelope, the key A is the board accent.
    fn runs(&self, is_envelope: bool) -> Result<Vec<PetRun>, String> {
        let mut runs = Vec::new();
        for (y, row) in self.rows.iter().enumerate() {
            let mut x = 0;
            for keys in row.chunk_by(|a, b| a == b) {
                if keys[0] != '.' {
                    let color = if is_envelope && keys[0] == 'A' { None } else { self.color(keys[0])? };
                    runs.push(PetRun { color, x: x as f64, y: y as f64, width: keys.len() as f64 });
                }
                x += keys.len();
            }
        }
        Ok(runs)
    }
}

/// `width` and `height` are the values of the file, and `keys` the characters that need no color.
fn pet_grid<'a>(
    palette: &'a Value,
    grid: &Value,
    width: &'a Value,
    height: &Value,
    keys: &[char],
) -> Result<Grid<'a>, String> {
    let colors = palette.as_object().filter(|colors| colors.values().all(|color| hex_color(color).is_some()));
    let palette = colors.ok_or("a palette value is not #rrggbb")?;
    let rows = grid.as_array().filter(|rows| equals(height, rows.len())).and_then(|rows| {
        let row =
            |row: &Value| Some(row.as_str()?.chars().collect::<Vec<char>>()).filter(|row| equals(width, row.len()));
        rows.iter().map(row).collect::<Option<Vec<_>>>()
    });
    let rows =
        rows.ok_or_else(|| format!("a grid is not {} rows of {} characters", py::str_of(height), py::str_of(width)))?;
    let is_known = |key: &char| keys.contains(key) || palette.contains_key(key.encode_utf8(&mut [0; 4]) as &str);
    if !rows.iter().flatten().all(is_known) {
        return Err("a grid key is not in its palette".into());
    }
    Ok(Grid { width, palette, rows })
}

/// The reason why the file is not valid, or the pets.
pub fn parse_pets(data: &Value) -> Result<Pets, LayoutError> {
    let version = item(data, "version")?;
    if !(py::is_int(version) && equals(version, 1)) {
        return Err("the version is not 1".to_owned().into());
    }
    let letter = item(data, "envelope")?;
    if !equals(item(letter, "width")?, 8) || !equals(item(letter, "height")?, 6) {
        return Err("the envelope is not 8 × 6".to_owned().into());
    }
    let (width, height) = (ENVELOPE_WIDTH.into(), ENVELOPE_HEIGHT.into());
    let envelope =
        pet_grid(item(letter, "palette")?, item(letter, "grid")?, &width, &height, &['.', 'A'])?.runs(true)?;
    let pet = |name: &&str| {
        let pets = item(data, "pets")?;
        parse_pet(name, present_item(pets, name, format!("the {name} is missing"))?, &envelope)
    };
    let pets = PETS[1..].iter().map(pet).collect::<Result<_, LayoutError>>()?;
    Ok(Pets { envelope, pets })
}

fn parse_pet(name: &str, data: &Value, envelope: &[PetRun]) -> Result<Pet, LayoutError> {
    let (width, height, palette) = (item(data, "width")?, item(data, "height")?, item(data, "palette")?);
    let anchor = pet_pair(item(data, "anchor")?, || format!("the {name} anchor is not two integers"))?;
    let (mirror, front, fps) = (item(data, "mirror")?, item(data, "envelopeFront")?, item(data, "walkFps")?);
    let (Some(mirror), Some(front)) = (mirror.as_bool(), front.as_bool()) else {
        return Err(format!("mirror or envelopeFront of the {name} is not true or false").into());
    };
    let walk_fps = py::float_of(fps).filter(|value| py::is_int(fps) && *value >= 1.0);
    let walk_fps = walk_fps.ok_or_else(|| format!("walkFps of the {name} is not a positive integer"))?;
    let frames = PET_FRAMES
        .iter()
        .map(|frame| {
            let missing = format!("the {name} frame {frame} is missing");
            let value = present_item(item(data, "frames")?, frame, missing)?;
            let grid = pet_grid(palette, item(value, "grid")?, width, height, &['.'])?;
            parse_frame(&format!("{name} {frame}"), value, &grid, mirror, front, envelope)
        })
        .collect::<Result<_, LayoutError>>()?;
    let number = width_number(width)?;
    let width = number.value();
    let reach = number.minus(&anchor.0)?;
    // The check of the grids refuses a height that is no number.
    let height = self::number(height).unwrap_or_default();
    Ok(Pet { width, height, anchor, mirror, walk_fps, reach, frames })
}

/// The width in `width - integer`
fn width_number(width: &Value) -> Result<PetNumber, String> {
    let fault = || format!("unsupported operand type(s) for -: '{}' and 'int'", type_name(width));
    PetNumber::of(width).ok_or_else(fault)
}

fn parse_frame(
    name: &str,
    value: &Value,
    grid: &Grid,
    mirror: bool,
    front: bool,
    envelope: &[PetRun],
) -> Result<PetSprite, LayoutError> {
    let over = item(value, "over")?.as_array().ok_or_else(|| format!("over of the {name} is not a list"))?;
    let over: Vec<(f64, f64)> = over
        .iter()
        .map(|pixel| {
            let (x, y) = pet_pair(pixel, || format!("over of the {name} is not two integers"))?;
            Ok((x.value(), y.value()))
        })
        .collect::<Result<_, String>>()?;
    let width = number(grid.width);
    for (x, y) in &over {
        if *x >= 0.0 && width.is_none() {
            let kind = type_name(grid.width);
            return Err(format!("'<' not supported between instances of 'int' and '{kind}'").into());
        }
        let is_inside =
            width.is_some_and(|width| (0.0..width).contains(x)) && (0.0..grid.rows.len() as f64).contains(y);
        if !is_inside {
            return Err(format!("over of the {name} is outside the frame").into());
        }
    }
    // Without a number, the grid has no rows, so there is no run and no pixel of `over`.
    let width = width.unwrap_or_default();
    let mut right = grid.runs(false)?;
    let mut left: Vec<PetRun> =
        right.iter().map(|run| PetRun { x: width - run.x - run.width, ..run.clone() }).collect();
    let mut held = None;
    let place = item(value, "envelope")?;
    if !place.is_null() {
        let (x, y) = pet_pair(place, || format!("the envelope of the {name} is not two integers"))?;
        let envelope_width = PetNumber::Int(ENVELOPE_WIDTH.into());
        let left_x = if mirror { width_number(grid.width)?.minus(&envelope_width)?.minus(&x)? } else { x.clone() };
        let places = [(x, y.clone()), (left_x, y)];
        let letters = places.each_ref().map(|(x, y)| envelope.iter().map(|run| run.moved(x, y)).collect::<Vec<_>>());
        for (side, (runs, letter)) in [&mut right, &mut left].into_iter().zip(letters).enumerate() {
            if front {
                runs.extend(letter);
                for (x, y) in &over {
                    let color = grid.color(grid.rows[*y as usize][*x as usize])?;
                    let x = if side == 0 { *x } else { width - 1.0 - x };
                    runs.push(PetRun { color, x, y: *y, width: 1.0 });
                }
            } else {
                runs.splice(0..0, letter);
            }
        }
        held = Some(places);
    }
    let left = if mirror { left } else { right.clone() };
    Ok(PetSprite { runs: [right, left], envelope: held })
}

/// The board pets as paint runs in sprite pixels (see assets/pets/README.md). A file that was read well is read once.
pub fn load_pets(path: &Path) -> Result<Arc<Pets>, LayoutError> {
    static LOADED: LazyLock<Mutex<HashMap<PathBuf, Arc<Pets>>>> = LazyLock::new(Mutex::default);
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pets) = loaded.get(path) {
        return Ok(pets.clone());
    }
    let pets = py::read_text(&read_file(path)?)
        .and_then(|text| py::json_loads(&text))
        .map_err(LayoutError::Invalid)
        .and_then(|data| parse_pets(&data))
        .map_err(|error| match error {
            LayoutError::Invalid(reason) => LayoutError::Invalid(format!("The pets file is not valid: {reason}")),
            error => error,
        })?;
    let pets = Arc::new(pets);
    loaded.insert(path.into(), pets.clone());
    Ok(pets)
}

fn sign(value: f64) -> f64 {
    f64::from(i8::from(value > 0.0) - i8::from(value < 0.0))
}

fn sign_or(value: f64, other: f64) -> f64 {
    if value == 0.0 { other } else { sign(value) }
}

/// Math.round of the approved preview: halves go up.
pub fn pet_round(value: f64) -> Result<f64, String> {
    floor(value + 0.5)
}

/// The frame and vertical offset of a tile choice, in ms; None at rest.
pub fn pet_tile_pose(t: f64) -> Option<(PetFrame, f64)> {
    if (0.0..80.0).contains(&t) || (240.0..320.0).contains(&t) {
        return Some((PetFrame::Crouch, 0.0));
    }
    let hop = (80.0..240.0).contains(&t);
    let frame = if t - 80.0 < 90.0 { PetFrame::Air } else { PetFrame::Air2 };
    hop.then(|| (frame, -8.0 * (PI * (t - 80.0) / 160.0).sin()))
}

/// Comfortable: the pet stands below the icon. Compact: the icon is level with the pet, so its front edge stops 12 px from the icon center.
pub fn pet_stop(pet: &Pet, scale: f64, receiver_x: f64, direction: f64) -> Result<f64, String> {
    Ok(receiver_x - direction * if scale > 1.0 { 12.0 } else { pet.reach.sum(12.0, 1.0)? })
}

/// The preview speed up to 600 px; a longer walk takes 2 s, so a wide board does not keep a flight slot for long.
pub fn pet_walk_ms(distance: f64) -> f64 {
    if distance == 0.0 {
        return 0.0;
    }
    distance / (distance / 1.1).clamp(120.0, 300.0).max(distance / 2.0) * 1000.0
}

/// A parabola from y0 to y1 whose top is height above the higher floor.
pub fn pet_jump_y(y0: f64, y1: f64, height: f64, u: f64) -> f64 {
    let top = y0.min(y1) - height;
    let a = y0 - top;
    let k = (y1 - y0) + 2.0 * a + 2.0 * (a * (y1 - top)).sqrt();
    y0 + (y1 - y0) * u - k * u * (1.0 - u)
}

/// The center of a provider icon, and the floor line of its card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PetEnd {
    pub x: f64,
    pub y: f64,
    pub floor: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PetPhase {
    Rise,
    Walk,
    Crouch,
    Jump,
    Land,
    Windup,
    Toss,
    Hop,
    Dive,
}

/// The phases (name, start, end) in ms of one pet message.
#[derive(Clone, Debug, PartialEq)]
pub struct PetPlan {
    /// 1 to the right, -1 to the left
    pub direction: f64,
    pub is_same_row: bool,
    pub phases: Vec<(PetPhase, f64, f64)>,
    /// The time when the envelope arrives
    pub arrival: f64,
    pub end: f64,
}

impl PetPlan {
    /// The start and the end of a phase that each plan has.
    fn phase(&self, name: PetPhase) -> (f64, f64) {
        self.phases.iter().find(|phase| phase.0 == name).map_or((0.0, 0.0), |(_, start, end)| (*start, *end))
    }
}

/// The plan of one pet message, from the positions at the start. With an error the flight does not start.
pub fn pet_plan(pet: &Pet, scale: f64, sender: PetEnd, receiver: PetEnd) -> Result<PetPlan, String> {
    let direction = sign_or(receiver.x - sender.x, -1.0);
    let stop = pet_stop(pet, scale, receiver.x, direction)?;
    let is_same_row = (receiver.floor - sender.floor).abs() < 1.0;
    let mut steps = vec![(PetPhase::Rise, 380.0)];
    if is_same_row {
        steps.push((PetPhase::Walk, pet_walk_ms((stop - sender.x).abs())));
    } else {
        if let Some(jump_x) = jump_start(stop, sender.x, scale) {
            steps.push((PetPhase::Walk, pet_walk_ms((jump_x - sender.x).abs())));
        }
        let jump = (260.0 + 0.5 * (receiver.floor - sender.floor).abs()).clamp(300.0, 620.0);
        steps.extend([(PetPhase::Crouch, 80.0), (PetPhase::Jump, jump), (PetPhase::Land, 80.0)]);
    }
    steps.extend([(PetPhase::Windup, 120.0), (PetPhase::Toss, 240.0), (PetPhase::Hop, 160.0), (PetPhase::Dive, 320.0)]);
    let (mut phases, mut t) = (Vec::new(), 0.0);
    for (name, duration) in steps {
        if duration > 0.0 {
            phases.push((name, t, t + duration));
            t += duration;
        }
    }
    let mut plan = PetPlan { direction, is_same_row, phases, arrival: 0.0, end: t + 200.0 };
    plan.arrival = plan.phase(PetPhase::Toss).1;
    Ok(plan)
}

/// Where the walk to the jump ends, or `None` when the pet jumps from its place.
fn jump_start(stop: f64, x: f64, scale: f64) -> Option<f64> {
    ((stop - x).abs() > 14.0 * scale).then(|| stop - sign(stop - x) * 14.0 * scale)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PetPose {
    pub frame: PetFrame,
    /// The feet point
    pub x: f64,
    pub y: f64,
    /// 1 to the right, -1 to the left
    pub face: f64,
    /// Only the pixels above this line show.
    pub clip: Option<f64>,
}

/// The frame, the feet point, the facing, and the floor clip of the pet at t, from the positions now; None after the dive.
pub fn pet_pose(
    pet: &Pet,
    scale: f64,
    plan: &PetPlan,
    t: f64,
    sender: PetEnd,
    receiver: PetEnd,
) -> Result<Option<PetPose>, String> {
    let Some(&(name, start, end)) = plan.phases.iter().find(|(_, start, end)| (*start..*end).contains(&t)) else {
        return Ok(None);
    };
    let (sx, fs, fr) = (sender.x, sender.floor, receiver.floor);
    let lt = t - start;
    let u = lt / (end - start);
    let stop = pet_stop(pet, scale, receiver.x, plan.direction)?;
    let jx = jump_start(stop, sx, scale).unwrap_or(sx);
    let first = sign_or(stop - sx, plan.direction);
    let jump_face = sign_or(stop - jx, plan.direction);
    let height = pet.height * scale;
    // From the toss on, the paws are empty: the envelope never shows in the pet again.
    let at_stop = |frame, y, clip| PetPose { frame, x: stop, y, face: plan.direction, clip };
    Ok(Some(match name {
        PetPhase::Rise => {
            let back = 1.0 + 2.4 * power(u - 1.0, 3.0) + 1.4 * power(u - 1.0, 2.0);
            let frame = if u < 0.7 { PetFrame::Air } else { PetFrame::Stand };
            PetPose { frame, x: sx, y: fs + height * (1.0 - back), face: first, clip: Some(fs) }
        }
        PetPhase::Walk => {
            let x1 = if plan.is_same_row { stop } else { jx };
            let frame = PetFrame::walking(lt, pet.walk_fps)?;
            PetPose { frame, x: sx + (x1 - sx) * u, y: fs, face: first, clip: None }
        }
        PetPhase::Crouch => PetPose { frame: PetFrame::Crouch, x: jx, y: fs, face: jump_face, clip: None },
        PetPhase::Jump => {
            let top = (9.0 * scale).min(fs.min(fr) - height - 2.0).max(0.0);
            let frame = if (lt / 90.0).floor() % 2.0 == 1.0 { PetFrame::Air2 } else { PetFrame::Air };
            PetPose { frame, x: jx + (stop - jx) * u, y: pet_jump_y(fs, fr, top, u), face: jump_face, clip: None }
        }
        PetPhase::Land => at_stop(PetFrame::Crouch, fr, None),
        PetPhase::Windup => at_stop(PetFrame::Toss, fr, None),
        PetPhase::Toss => at_stop(PetFrame::Release, fr, None),
        PetPhase::Hop => at_stop(PetFrame::Release, fr - 4.0 * scale * (PI * u).sin(), None),
        PetPhase::Dive => at_stop(PetFrame::Release, fr + height * power(u, 3.0), Some(fr)),
    }))
}

/// A frame at its place on the board in px
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PetBox<'a> {
    pub runs: &'a [PetRun],
    pub left: i64,
    pub top: i64,
    pub is_flipped: bool,
}

/// The place of a frame with its feet at (x, y). The error is also the one that the baseline has when it then draws the runs at this place.
pub fn pet_box(pet: &Pet, scale: f64, frame: PetFrame, x: f64, y: f64, face: f64) -> Result<PetBox<'_>, String> {
    let (left, top, is_flipped) = frame_place(pet, scale, x, y, face)?;
    let side = usize::from(is_flipped);
    let frame = &pet.frames[frame as usize];
    if let Some(places) = &frame.envelope {
        let (x, y) = &places[side];
        drawable(x.sum(0.0, scale)?)?;
        drawable(y.sum(0.0, scale)?)?;
    }
    drawable(left)?;
    Ok(PetBox { runs: &frame.runs[side], left: left as i64, top: top as i64, is_flipped })
}

/// The left and the top of a frame, and if it faces left
fn frame_place(pet: &Pet, scale: f64, x: f64, y: f64, face: f64) -> Result<(f64, f64, bool), String> {
    let is_flipped = pet.mirror && face < 0.0;
    let anchor_x = if is_flipped { &pet.reach } else { &pet.anchor.0 };
    Ok((pet_round(x - anchor_x.sum(0.0, scale)?)?, pet_round(y - pet.height * scale)?, is_flipped))
}

/// The top-left of the flying envelope during the toss, else None.
///
/// The error is also the line of a `TypeError` that the baseline does not catch, for a pets file with no envelope place in the toss frame: the
/// drawing of the flight ends there, with no particles and no `pop` of its clip.
pub fn pet_envelope(
    pet: &Pet,
    scale: f64,
    plan: &PetPlan,
    t: f64,
    receiver: PetEnd,
) -> Result<Option<(i64, i64)>, String> {
    let (start, end) = plan.phase(PetPhase::Toss);
    if !(start..end).contains(&t) {
        return Ok(None);
    }
    let stop = pet_stop(pet, scale, receiver.x, plan.direction)?;
    let (left, top, is_flipped) = frame_place(pet, scale, stop, receiver.floor, plan.direction)?;
    let places = pet.frames[PetFrame::Toss as usize].envelope.as_ref();
    let (ex, ey) = &places.ok_or("TypeError: 'NoneType' object is not subscriptable")?[usize::from(is_flipped)];
    let (x0, y0) = (ex.sum(left, scale)?, ey.sum(top, scale)?);
    let (x1, y1) = (receiver.x - 4.0 * scale, receiver.y - 3.0 * scale);
    let over = -9.0 * scale;
    let (cx, cy) = ((x0 + x1) / 2.0, if y0 <= y1 { ey.sum(top + over, scale)? } else { y1 + over });
    let p = 1.0 - power(1.0 - (t - start) / (end - start), 2.0);
    let q = 1.0 - p;
    let axis = |a: f64, b: f64, c: f64| {
        drawable(pet_round(q * q * a + 2.0 * q * p * b + p * p * c)?).map(|place| place as i64)
    };
    Ok(Some((axis(x0, cx, x1)?, axis(y0, cy, y1)?)))
}

/// A dot of 2 × 2 px
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PetParticle {
    pub x: i64,
    pub y: i64,
    pub alpha: f64,
}

/// The particles at t: ground puffs at the start and the dive, sparkles at the icon.
pub fn pet_particles(
    pet: &Pet,
    scale: f64,
    plan: &PetPlan,
    t: f64,
    sender: PetEnd,
    receiver: PetEnd,
) -> Result<Vec<PetParticle>, String> {
    const GROUND: &[f64] = &[200.0, 250.0, 290.0, 340.0];
    const AROUND: &[f64] = &[0.0, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0];
    let stop = pet_stop(pet, scale, receiver.x, plan.direction)?;
    let bursts = [
        (sender.x, sender.floor - 1.0, 0.0, GROUND),
        (receiver.x, receiver.y, plan.arrival, AROUND),
        (stop, receiver.floor - 1.0, plan.phase(PetPhase::Dive).0, GROUND),
    ];
    let mut particles = Vec::new();
    for (x, y, start, angles) in bursts {
        let v = (t - start) / 360.0;
        if !(0.0..1.0).contains(&v) {
            continue;
        }
        let radius = (5.0 + 11.0 * (1.0 - power(1.0 - v, 3.0))) * scale / 2.0;
        let alpha = if v < 0.5 { 1.0 } else { 1.0 - (v - 0.5) / 0.5 };
        for angle in angles {
            let (sin, cos) = (angle.to_radians().sin(), angle.to_radians().cos());
            let [x, y] = [pet_round(x + radius * cos - 1.0)? as i64, pet_round(y + radius * sin - 1.0)? as i64];
            particles.push(PetParticle { x, y, alpha });
        }
    }
    Ok(particles)
}

/// (row index, alpha) of the card tints: the sender at the start, the receiver from just before the toss lands.
pub fn pet_tints(plan: &PetPlan, t: f64) -> Vec<(usize, f64)> {
    let times = [(0.0, 520.0), (plan.arrival - 120.0, plan.end)];
    let alpha = |(start, end): (f64, f64)| {
        let shown = (start..end).contains(&t);
        if shown { ((t - start) / 120.0).min((end - t) / 240.0).clamp(0.0, 1.0) } else { 0.0 }
    };
    times.into_iter().map(alpha).enumerate().filter(|(_, alpha)| *alpha > 0.0).collect()
}
