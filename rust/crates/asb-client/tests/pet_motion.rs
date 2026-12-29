//! `android/app/src/test/resources/pet-motion.json`: the motion of the board pets, for the tests of the Android app. After a wanted change of the motion:
//! `ASB_UPDATE_PET_FIXTURE=1 cargo test -p asb-client --test pet_motion` writes it again.

use std::fs;
use std::path::Path;

use asb_client::logic::pets::{
    PET_FRAMES, Pet, PetEnd, PetPhase, PetRun, load_pets, pet_box, pet_envelope, pet_particles, pet_plan, pet_pose,
    pet_tints,
};
use asb_core::js::number_text;
use asb_core::machine_update::sha256_hex;
use serde_json::{Map, Value, json};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const STEP_MS: usize = 30;
/// The sender, the receiver (each with the center and the floor line of its icon), and the scale: the same row in both directions, and two other rows.
const CASES: [([i32; 3], [i32; 3], i32); 4] = [
    ([40, 20, 70], [300, 20, 70], 2),
    ([25, 20, 70], [25, 260, 310], 2),
    ([25, 300, 316], [25, 40, 56], 1),
    ([400, 120, 170], [60, 20, 70], 2),
];

fn runs_text(runs: &[PetRun]) -> String {
    let run = |PetRun { color, x, y, width }: &PetRun| {
        let [x, y, width] = [x, y, width].map(|number| number_text(*number));
        format!("{},{x},{y},{width};", color.as_deref().unwrap_or("A"))
    };
    runs.iter().map(run).collect()
}

fn phase_name(phase: PetPhase) -> String {
    format!("{phase:?}").to_lowercase()
}

fn case_of(pet: &Pet, (sender, receiver, scale): ([i32; 3], [i32; 3], i32)) -> Value {
    let end = |[x, y, floor]: [i32; 3]| PetEnd { x: x.into(), y: y.into(), floor: floor.into() };
    let (from, to, size) = (end(sender), end(receiver), f64::from(scale));
    let plan = pet_plan(pet, size, from, to).unwrap();
    let sample = |t: usize| {
        let at = t as f64;
        let pose = pet_pose(pet, size, &plan, at, from, to).unwrap();
        let place = pose.as_ref().map(|pose| pet_box(pet, size, pose.frame, pose.x, pose.y, pose.face).unwrap());
        let particles = pet_particles(pet, size, &plan, at, from, to).unwrap();
        let tints: Map<_, _> =
            pet_tints(&plan, at).into_iter().map(|(card, tint)| (card.to_string(), json!(tint))).collect();
        json!({
            "box": place.map(|place| json!({ "flip": place.is_flipped, "left": place.left, "top": place.top })),
            "envelope": pet_envelope(pet, size, &plan, at, to).unwrap(),
            "particles": particles.iter().map(|item| json!([item.x, item.y, item.alpha])).collect::<Vec<_>>(),
            "pose": pose.map(|pose| json!({ "clip": pose.clip, "face": pose.face, "frame": PET_FRAMES[pose.frame as usize],
                "x": pose.x, "y": pose.y })),
            "t": t,
            "tints": tints,
        })
    };
    let phases: Vec<_> = plan.phases.iter().map(|(name, start, end)| json!([phase_name(*name), start, end])).collect();
    let samples: Vec<_> = (0..).step_by(STEP_MS).take_while(|t| (*t as f64) < plan.end).map(sample).collect();
    json!({
        "plan": { "direction": plan.direction, "end": plan.end, "phases": phases, "sameRow": plan.is_same_row, "ta": plan.arrival },
        "receiver": receiver, "samples": samples, "scale": scale, "sender": sender,
    })
}

/// The places where the two differ, by the rule of `PetMotionTest.kt`: numbers within 1e-6.
fn differences(path: &str, wanted: &Value, got: &Value, found: &mut Vec<String>) {
    match (wanted, got) {
        (Value::Object(left), Value::Object(right)) if left.len() == right.len() => {
            for (key, value) in left {
                differences(&format!("{path}.{key}"), value, right.get(key).unwrap_or(&Value::Null), found);
            }
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                differences(&format!("{path}[{index}]"), left, right, found);
            }
        }
        (Value::Number(left), Value::Number(right))
            if (left.as_f64().unwrap() - right.as_f64().unwrap()).abs() <= 1e-6 => {}
        _ if wanted == got => {}
        _ => found.push(format!("{path}: {wanted} is now {got}")),
    }
}

#[test]
fn the_fixture_of_the_android_app_has_the_motion_of_the_board() {
    let pets = load_pets(&Path::new(ROOT).join("assets/pets/pets.json")).unwrap();
    let of_pet = |name: &str| {
        let pet = pets.pet(name).unwrap();
        let frame = |runs: &Vec<PetRun>| runs_text(runs) + "|";
        let runs: String = pet.frames.iter().flat_map(|sprite| sprite.runs.iter().map(frame)).collect();
        json!({ "cases": CASES.map(|case| case_of(pet, case)), "runsSha256": sha256_hex(runs.as_bytes()) })
    };
    let made = json!({
        "envelopeSha256": sha256_hex(runs_text(&pets.envelope).as_bytes()),
        "pets": { "cat": of_pet("cat"), "crab": of_pet("crab"), "pigeon": of_pet("pigeon") },
    });
    let file = Path::new(ROOT).join("android/app/src/test/resources/pet-motion.json");
    if std::env::var_os("ASB_UPDATE_PET_FIXTURE").is_some() {
        fs::write(&file, made.to_string() + "\n").unwrap();
    }
    let mut found = Vec::new();
    differences("", &serde_json::from_slice(&fs::read(file).unwrap()).unwrap(), &made, &mut found);
    assert!(found.is_empty(), "{} differences\n{}", found.len(), found[..found.len().min(20)].join("\n"));
}
