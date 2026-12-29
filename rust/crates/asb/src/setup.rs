//! `asb setup` (port of `scripts/asb-setup.mjs`): checks the system, starts the engine at each login, and adds the features that the user picks.

use std::cell::RefCell;
use std::io::{self, Read};
use std::time::{Duration, Instant};

use asb_core::platform::Platform;

use crate::doctor::{Report, engine_ready, format as doctor_lines};
use crate::features::bridge::setup_bridge;
use crate::features::phone::{PhoneSetup, answer_parts, enable_phone};
use crate::features::{
    Action, FEATURES, Feature, FeatureContext, FeatureId, State, add_default_features, change_features,
    default_features, group_hint, list_features,
};
use crate::group::Questions;
use crate::service::BoxFuture;

const USAGE: &str = "Usage: asb setup [--yes] [--add <id>[,<id>...]]... [--address <address>]... | --only board|bridge [--yes] [--address <address>]... (--address adds phone)";
/// How long setup waits for the engine that it started.
pub const START_LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Board,
    Bridge,
}

#[derive(Debug, Default)]
struct Parsed<'a> {
    yes: bool,
    only: Option<Part>,
    addresses: Vec<&'a str>,
    /// Each one once, in the order of the command line.
    add: Vec<&'static Feature>,
}

fn parse_args<'a>(args: &[&'a str]) -> Option<Parsed<'a>> {
    let mut parsed = Parsed::default();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--yes" if !parsed.yes => parsed.yes = true,
            "--only" if parsed.only.is_none() => {
                parsed.only = Some(match args.next()? {
                    "board" => Part::Board,
                    "bridge" => Part::Bridge,
                    _ => return None,
                });
            }
            "--address" => {
                let address = args.next().filter(|address| !address.is_empty() && !address.starts_with("--"))?;
                parsed.addresses.push(address);
            }
            "--add" => {
                for word in args.next()?.split(',') {
                    parsed.add.push(Feature::of(word)?);
                }
            }
            _ => return None,
        }
    }
    if parsed.only.is_some() && !parsed.add.is_empty()
        || parsed.only == Some(Part::Bridge) && !parsed.addresses.is_empty()
    {
        return None;
    }
    if !parsed.addresses.is_empty() {
        parsed.add.push(&FEATURES[FeatureId::Phone as usize]);
    }
    let mut known = Vec::new();
    parsed.add.retain(|feature| {
        let is_new = !known.contains(&feature.word);
        known.push(feature.word);
        is_new
    });
    Some(parsed)
}

type InstallFn<'a> = &'a dyn Fn() -> BoxFuture<'a, io::Result<i32>>;

/// What setup uses besides the features. Tests give their own.
pub struct SetupOptions<'a, 'features> {
    pub features: FeatureContext<'features>,
    /// `process.stdout.write`, for a question with no line end.
    pub write: &'a dyn Fn(&str),
    /// The checks of `asb doctor` without the firewall part.
    pub doctor: &'a dyn Fn() -> io::Result<Report>,
    /// `asb service install`
    pub install_service: InstallFn<'a>,
    /// `asb engine install` of Windows
    pub install_engine: InstallFn<'a>,
    pub start_limit: Duration,
}

fn failure<T>(message: impl Into<String>) -> io::Result<T> {
    Err(io::Error::other(message.into()))
}

/// The features of an answer to the menu, in the typed order.
fn picked(answer: &str) -> io::Result<Vec<&'static Feature>> {
    let mut known = Vec::new();
    for part in answer_parts(answer) {
        let is_number = part.bytes().all(|byte| byte.is_ascii_digit()) && !part.starts_with('0');
        let feature = part.parse::<usize>().ok().filter(|_| is_number).and_then(|number| FEATURES.get(number - 1));
        match feature {
            Some(feature) if !known.iter().any(|other: &&Feature| other.id == feature.id) => known.push(feature),
            _ => return failure(format!("Enter numbers from 1 to {}.", FEATURES.len())),
        }
    }
    Ok(known)
}

async fn run(parsed: &Parsed<'_>, options: &SetupOptions<'_, '_>, ask: &dyn Fn(&str) -> String) -> io::Result<()> {
    let context = &options.features;
    let FeatureContext { platform, print, bridge, .. } = *context;
    if parsed.only == Some(Part::Bridge) {
        let state =
            bridge.status().map_err(|error| io::Error::other(format!("ASB cannot check ASB Bridge: {error}")))?;
        let result = setup_bridge(&state, bridge, print);
        print("The board is not set up. To add it, run: asb setup --only board");
        if result.has_failure {
            return failure(
                "ASB Bridge is not installed for every app. Fix the warnings above, then run asb setup --only bridge.",
            );
        }
        return Ok(());
    }
    // 0. Check the system, as asb doctor does.
    if platform == Platform::Linux || platform.is_windows() {
        let report = (options.doctor)()?;
        doctor_lines(&report).iter().for_each(|line| print(line));
        if !engine_ready(&report.checks) {
            return failure(
                "The ASB engine cannot run on this system. Install the missing packages, then run asb setup again.",
            );
        }
    }
    // 1. Autostart, then wait for the engine.
    let install = if platform.is_windows() { options.install_engine } else { options.install_service };
    if install().await? != 0 {
        return failure("ASB cannot install its autostart.");
    }
    let deadline = Instant::now() + options.start_limit;
    let runtime = loop {
        if let Some(runtime) = (context.find)().await {
            break runtime;
        }
        if Instant::now() >= deadline {
            return failure("The ASB engine does not answer. Check asb engine status.");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let phone = PhoneSetup {
        runtime: Some(&runtime),
        addresses: &parsed.addresses,
        is_board_only: parsed.only == Some(Part::Board),
        ask: if parsed.yes { None } else { Some(ask) },
    };
    if phone.is_board_only {
        enable_phone(&phone, context, print).await?;
        print("To add ASB Bridge later, run: asb setup --only bridge");
        print(group_hint(platform));
        return Ok(());
    }
    let selected = if parsed.yes || !parsed.add.is_empty() { parsed.add.clone() } else { ask_features(context, ask)? };
    let results = change_features(&selected, Action::Add, context, &phone).await;
    add_default_features(context, &selected, false)?;
    print("To add features later, run asb features add <id>, or open Preferences > Features.");
    let failed = results.iter().filter(|(_, change)| change.outcome.is_failure());
    let failed: Vec<&str> = failed.map(|(feature, _)| feature.word).collect();
    if failed.is_empty() {
        return Ok(());
    }
    failure(format!(
        "Some features are not set up: {}. Fix the warnings above, then run asb features add {}.",
        failed.join(", "),
        failed.join(" ")
    ))
}

fn ask_features(context: &FeatureContext, ask: &dyn Fn(&str) -> String) -> io::Result<Vec<&'static Feature>> {
    let print = context.print;
    print("ASB is set up: the board lists and opens your sessions.");
    print("Some features are on by default. Add other features?");
    let defaults = default_features(&FeatureContext { print: &|_| {}, ..*context });
    for (index, row) in list_features(context).iter().enumerate() {
        let is_default = defaults.iter().any(|feature| feature.id == row.feature.id);
        let mark = if is_default && row.state != State::Unavailable { ", picked by default" } else { "" };
        print(&format!("  {}. {} ({}{mark})", index + 1, row.feature.name, row.state.words()));
    }
    let answer = ask("Enter numbers, or press Enter for no other features: ");
    if answer.is_empty() { Ok(Vec::new()) } else { picked(&answer) }
}

/// `main(args, options)` of `scripts/asb-setup.mjs`: the exit code. It needs a `LocalSet`.
pub async fn main(args: &[&str], options: &SetupOptions<'_, '_>, input: &mut dyn Read) -> i32 {
    let print_error = options.features.print_error;
    let Some(parsed) = parse_args(args) else {
        print_error(USAGE);
        return 2;
    };
    // One reader for all questions, because one piece of the input can have two answers.
    let questions = RefCell::new(Questions::new(input, options.write));
    let ask = |question: &str| questions.borrow_mut().ask(question);
    match run(&parsed, options, &ask).await {
        Ok(()) => 0,
        Err(error) => {
            print_error(&format!("asb setup: {error}"));
            1
        }
    }
}
