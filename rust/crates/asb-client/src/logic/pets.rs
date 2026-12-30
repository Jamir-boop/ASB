//! The pets that carry a message between two cards: the sprite file, the plan of a flight, and what shows at each time.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde::Deserialize;
use serde_json::Value;

use super::layout_file::{LayoutError, read_file};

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
    pub fn walking(ms: f64, walk_fps: f64) -> Self {
        WALK_FRAMES[(ms * walk_fps / 1000.0).floor().rem_euclid(4.0) as usize]
    }
}

/// Pixels of one color in one row of a sprite. No color is the accent of the board.
#[derive(Clone, Debug, PartialEq)]
pub struct PetRun {
    pub color: Option<String>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
}

/// The runs of a frame and the place of the envelope in it. The second one of each is for a pet that faces left.
#[derive(Clone, Debug, PartialEq)]
pub struct PetSprite {
    pub runs: [Vec<PetRun>; 2],
    pub envelope: Option<[(f64, f64); 2]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pet {
    pub width: f64,
    pub height: f64,
    /// The feet point
    pub anchor: (f64, f64),
    pub mirror: bool,
    pub walk_fps: f64,
    /// From the feet point to the right side, and from the left side to the feet point of a pet that faces left
    pub reach: f64,
    /// In the order of `PET_FRAMES`
    pub frames: Vec<PetSprite>,
}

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

/// `assets/pets/pets.json` (see the README there)
#[derive(Deserialize)]
struct PetsFile {
    envelope: Letter,
    pets: HashMap<String, PetFile>,
}

#[derive(Deserialize)]
struct Letter {
    width: usize,
    height: usize,
    palette: Palette,
    grid: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PetFile {
    width: usize,
    height: usize,
    palette: Palette,
    anchor: (f64, f64),
    mirror: bool,
    envelope_front: bool,
    walk_fps: f64,
    frames: HashMap<String, FrameFile>,
}

#[derive(Deserialize)]
struct FrameFile {
    grid: Vec<String>,
    /// The pixels that stay over an envelope in front
    over: Vec<(usize, usize)>,
    envelope: Option<(f64, f64)>,
}

/// The color of each key of a grid. `None` is the accent of the board.
type Palette = HashMap<char, Option<String>>;

fn color_of(palette: &Palette, key: char) -> Result<Option<String>, String> {
    palette.get(&key).cloned().ok_or_else(|| format!("the grid key {key} has no color"))
}

/// A run for each run of equal keys, row by row
fn grid_runs(grid: &[String], width: usize, height: usize, palette: &Palette) -> Result<Vec<PetRun>, String> {
    let rows: Vec<Vec<char>> = grid.iter().map(|row| row.chars().collect()).collect();
    if rows.len() != height || rows.iter().any(|row| row.len() != width) {
        return Err(format!("a grid is not {height} rows of {width} characters"));
    }
    let mut runs = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        let mut x = 0;
        for keys in row.chunk_by(|a, b| a == b) {
            if keys[0] != '.' {
                let color = color_of(palette, keys[0])?;
                runs.push(PetRun { color, x: x as f64, y: y as f64, width: keys.len() as f64 });
            }
            x += keys.len();
        }
    }
    Ok(runs)
}

fn parse_pets(data: &[u8]) -> Result<Pets, String> {
    let mut file: PetsFile = serde_json::from_slice(data).map_err(|error| error.to_string())?;
    let letter = &mut file.envelope;
    letter.palette.insert('A', None);
    let envelope = grid_runs(&letter.grid, letter.width, letter.height, &letter.palette)?;
    let pet = |name: &&str| {
        let pet = file.pets.get(*name).ok_or_else(|| format!("the {name} is missing"))?;
        parse_pet(pet, &envelope, file.envelope.width as f64).map_err(|error| format!("{name}: {error}"))
    };
    let pets = PETS[1..].iter().map(pet).collect::<Result<_, _>>()?;
    Ok(Pets { envelope, pets })
}

fn parse_pet(pet: &PetFile, envelope: &[PetRun], envelope_width: f64) -> Result<Pet, String> {
    let frame = |name: &&str| {
        let frame = pet.frames.get(*name).ok_or_else(|| format!("the frame {name} is missing"))?;
        let runs = |is_flipped| frame_runs(pet, frame, envelope, envelope_width, is_flipped);
        let place = |is_flipped| frame.envelope.map(|(x, y)| (flipped(pet, is_flipped, x, envelope_width), y));
        Ok(PetSprite {
            runs: [runs(false)?, runs(pet.mirror)?],
            envelope: place(false).zip(place(pet.mirror)).map(<[_; 2]>::from),
        })
    };
    Ok(Pet {
        width: pet.width as f64,
        height: pet.height as f64,
        anchor: pet.anchor,
        mirror: pet.mirror,
        walk_fps: pet.walk_fps,
        reach: pet.width as f64 - pet.anchor.0,
        frames: PET_FRAMES.iter().map(frame).collect::<Result<_, String>>()?,
    })
}

/// The left end of a part of this width in the frame, also in one that faces left
fn flipped(pet: &PetFile, is_flipped: bool, x: f64, width: f64) -> f64 {
    if is_flipped { pet.width as f64 - x - width } else { x }
}

fn frame_runs(
    pet: &PetFile,
    frame: &FrameFile,
    envelope: &[PetRun],
    envelope_width: f64,
    is_flipped: bool,
) -> Result<Vec<PetRun>, String> {
    let mut runs = grid_runs(&frame.grid, pet.width, pet.height, &pet.palette)?;
    for run in &mut runs {
        run.x = flipped(pet, is_flipped, run.x, run.width);
    }
    let Some((x, y)) = frame.envelope else { return Ok(runs) };
    let left = flipped(pet, is_flipped, x, envelope_width);
    let letter = envelope.iter().map(|run| PetRun { x: left + run.x, y: y + run.y, ..run.clone() });
    if !pet.envelope_front {
        runs.splice(0..0, letter);
        return Ok(runs);
    }
    runs.extend(letter);
    for (x, y) in &frame.over {
        let key = frame.grid.get(*y).and_then(|row| row.chars().nth(*x));
        let color = color_of(&pet.palette, key.ok_or("a pixel of over is outside the frame")?)?;
        runs.push(PetRun { color, x: flipped(pet, is_flipped, *x as f64, 1.0), y: *y as f64, width: 1.0 });
    }
    Ok(runs)
}

/// The board pets as paint runs in sprite pixels. A file that was read well is read once.
pub fn load_pets(path: &Path) -> Result<Arc<Pets>, LayoutError> {
    static LOADED: LazyLock<Mutex<HashMap<PathBuf, Arc<Pets>>>> = LazyLock::new(Mutex::default);
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pets) = loaded.get(path) {
        return Ok(pets.clone());
    }
    let pets = parse_pets(&read_file(path)?)
        .map_err(|error| LayoutError::Invalid(format!("The pets file is not valid: {error}")))?;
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

/// Halves go up.
pub fn pet_round(value: f64) -> f64 {
    (value + 0.5).floor()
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
pub fn pet_stop(pet: &Pet, scale: f64, receiver_x: f64, direction: f64) -> f64 {
    receiver_x - direction * if scale > 1.0 { 12.0 } else { 12.0 + pet.reach }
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

/// The plan of one pet message, from the positions at the start.
pub fn pet_plan(pet: &Pet, scale: f64, sender: PetEnd, receiver: PetEnd) -> PetPlan {
    let direction = sign_or(receiver.x - sender.x, -1.0);
    let stop = pet_stop(pet, scale, receiver.x, direction);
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
    plan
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
pub fn pet_pose(pet: &Pet, scale: f64, plan: &PetPlan, t: f64, sender: PetEnd, receiver: PetEnd) -> Option<PetPose> {
    let &(name, start, end) = plan.phases.iter().find(|(_, start, end)| (*start..*end).contains(&t))?;
    let (sx, fs, fr) = (sender.x, sender.floor, receiver.floor);
    let lt = t - start;
    let u = lt / (end - start);
    let stop = pet_stop(pet, scale, receiver.x, plan.direction);
    let jx = jump_start(stop, sx, scale).unwrap_or(sx);
    let first = sign_or(stop - sx, plan.direction);
    let jump_face = sign_or(stop - jx, plan.direction);
    let height = pet.height * scale;
    // From the toss on, the paws are empty: the envelope never shows in the pet again.
    let at_stop = |frame, y, clip| PetPose { frame, x: stop, y, face: plan.direction, clip };
    Some(match name {
        PetPhase::Rise => {
            let back = 1.0 + 2.4 * (u - 1.0).powi(3) + 1.4 * (u - 1.0).powi(2);
            let frame = if u < 0.7 { PetFrame::Air } else { PetFrame::Stand };
            PetPose { frame, x: sx, y: fs + height * (1.0 - back), face: first, clip: Some(fs) }
        }
        PetPhase::Walk => {
            let x1 = if plan.is_same_row { stop } else { jx };
            let frame = PetFrame::walking(lt, pet.walk_fps);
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
        PetPhase::Dive => at_stop(PetFrame::Release, fr + height * u.powi(3), Some(fr)),
    })
}

/// A frame at its place on the board in px
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PetBox<'a> {
    pub runs: &'a [PetRun],
    pub left: i64,
    pub top: i64,
    pub is_flipped: bool,
}

/// The place of a frame with its feet at (x, y)
pub fn pet_box(pet: &Pet, scale: f64, frame: PetFrame, x: f64, y: f64, face: f64) -> PetBox<'_> {
    let (left, top, is_flipped) = frame_place(pet, scale, x, y, face);
    let runs = &pet.frames[frame as usize].runs[usize::from(is_flipped)];
    PetBox { runs, left: left as i64, top: top as i64, is_flipped }
}

/// The left and the top of a frame, and if it faces left
fn frame_place(pet: &Pet, scale: f64, x: f64, y: f64, face: f64) -> (f64, f64, bool) {
    let is_flipped = pet.mirror && face < 0.0;
    let anchor_x = if is_flipped { pet.reach } else { pet.anchor.0 };
    (pet_round(x - anchor_x * scale), pet_round(y - pet.height * scale), is_flipped)
}

/// The top-left of the flying envelope during the toss, else None.
pub fn pet_envelope(pet: &Pet, scale: f64, plan: &PetPlan, t: f64, receiver: PetEnd) -> Option<(i64, i64)> {
    let (start, end) = plan.phase(PetPhase::Toss);
    if !(start..end).contains(&t) {
        return None;
    }
    let stop = pet_stop(pet, scale, receiver.x, plan.direction);
    let (left, top, is_flipped) = frame_place(pet, scale, stop, receiver.floor, plan.direction);
    let (ex, ey) = pet.frames[PetFrame::Toss as usize].envelope?[usize::from(is_flipped)];
    let (x0, y0) = (left + ex * scale, top + ey * scale);
    let (x1, y1) = (receiver.x - 4.0 * scale, receiver.y - 3.0 * scale);
    let (cx, cy) = ((x0 + x1) / 2.0, y0.min(y1) - 9.0 * scale);
    let p = 1.0 - (1.0 - (t - start) / (end - start)).powi(2);
    let q = 1.0 - p;
    let axis = |a: f64, b: f64, c: f64| pet_round(q * q * a + 2.0 * q * p * b + p * p * c) as i64;
    Some((axis(x0, cx, x1), axis(y0, cy, y1)))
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
) -> Vec<PetParticle> {
    const GROUND: &[f64] = &[200.0, 250.0, 290.0, 340.0];
    const AROUND: &[f64] = &[0.0, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0];
    let stop = pet_stop(pet, scale, receiver.x, plan.direction);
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
        let radius = (5.0 + 11.0 * (1.0 - (1.0 - v).powi(3))) * scale / 2.0;
        let alpha = if v < 0.5 { 1.0 } else { 1.0 - (v - 0.5) / 0.5 };
        for angle in angles {
            let (sin, cos) = (angle.to_radians().sin(), angle.to_radians().cos());
            let [x, y] = [x + radius * cos - 1.0, y + radius * sin - 1.0].map(|place| pet_round(place) as i64);
            particles.push(PetParticle { x, y, alpha });
        }
    }
    particles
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
