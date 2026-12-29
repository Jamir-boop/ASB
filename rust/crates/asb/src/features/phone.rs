//! Phone access as one feature: the choice of the network addresses, and the firewall rule that a person must run.

use std::collections::HashSet;
use std::io;
use std::net::Ipv4Addr;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::machine_group::object;
use asb_core::platform::Platform;
use asb_engine::instance::{RequestOptions, ServiceRuntime};
use regex::Regex;

use super::FeatureContext;
use crate::doctor::{firewall_state, linux_firewall_lines, root_command};
use crate::group::{api, items, network_text, shown};

/// What the caller of `enable_phone` already knows. The default is the one of `asb features add phone`.
#[derive(Clone, Copy, Default)]
pub struct PhoneSetup<'a> {
    pub runtime: Option<&'a ServiceRuntime>,
    pub addresses: &'a [&'a str],
    /// `asb setup --only board`: the saved addresses count only while phone access is on.
    pub is_board_only: bool,
    /// Asks a question. `None` takes the defaults.
    pub ask: Option<&'a dyn Fn(&str) -> String>,
}

pub(super) fn is_ipv4(address: &str) -> bool {
    address.parse::<Ipv4Addr>().is_ok()
}

/// The rule for a person. ASB never runs it.
pub fn firewall_command(addresses: &[String], port: &str, program: &str) -> String {
    format!(
        "New-NetFirewallRule -DisplayName \"ASB engine\" -Direction Inbound -Action Allow -Protocol TCP -LocalPort {port} -LocalAddress {} -Program \"{program}\"",
        addresses.join(",")
    )
}

/// `answer.split(/[\s,]+/)`
pub(crate) fn answer_parts(answer: &str) -> Vec<&str> {
    static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff},--\u{85}]+").expect("a constant pattern"));
    GAP.split(answer).collect()
}

fn choose_addresses(current: &Lossless, phone: &PhoneSetup, print: &dyn Fn(&str)) -> io::Result<Vec<String>> {
    let failure = |message: String| Err(io::Error::other(message));
    let rows = items(current.get("addresses"));
    let listed: Vec<String> = rows.iter().map(|row| shown(row.get("address"))).collect();
    if listed.is_empty() {
        return failure(
            "No private network address is on this PC. Connect to a network, then run asb setup again.".to_owned(),
        );
    }
    if !phone.addresses.is_empty() {
        let mut known = HashSet::new();
        if !phone.addresses.iter().all(|address| listed.iter().any(|item| item == address) && known.insert(*address)) {
            return failure(format!("Choose network addresses on this PC: {}.", listed.join(", ")));
        }
        return Ok(phone.addresses.iter().map(|address| (*address).to_owned()).collect());
    }
    let is_enabled = current.get("enabled").is_some_and(|value| js::truthy(&value.to_value()));
    let mut fallback: Vec<String> = Vec::new();
    if is_enabled || !phone.is_board_only {
        let saved = items(current.get("bindAddresses")).iter().map(|address| shown(Some(address)));
        fallback.extend(saved.filter(|address| listed.contains(address)));
    }
    if fallback.is_empty() {
        let is_lan = |row: &Lossless| shown(row.get("kind")) == "lan";
        fallback.push(listed[rows.iter().position(is_lan).unwrap_or(0)].clone());
    }
    let Some(ask) = phone.ask else { return Ok(fallback) };
    print("Network addresses on this PC:");
    for (index, (row, address)) in rows.iter().zip(&listed).enumerate() {
        let kind = shown(row.get("kind"));
        let kind = match kind.as_str() {
            "lan" => "home network",
            "zerotier" => "ZeroTier",
            "tailscale" => "Tailscale",
            kind => kind,
        };
        print(&format!("  {}. {address} ({kind}, {})", index + 1, shown(row.get("interface"))));
    }
    let number = |address| listed.iter().position(|item| item == address).map_or(0, |index| index + 1).to_string();
    let defaults = fallback.iter().map(number).collect::<Vec<_>>().join(" ");
    let answer = ask(&format!("Turn on network access for which addresses? Enter the numbers [{defaults}]: "));
    if answer.is_empty() {
        return Ok(fallback);
    }
    let mut known = HashSet::new();
    let chosen = answer_parts(&answer).into_iter().map(|part| {
        let number = js::parse_number(part);
        let index =
            (number.fract() == 0.0 && number >= 1.0 && number <= listed.len() as f64).then_some(number as usize)?;
        known.insert(index).then(|| listed[index - 1].clone())
    });
    match chosen.collect() {
        Some(chosen) => Ok(chosen),
        None => failure(format!("Enter numbers from 1 to {}.", listed.len())),
    }
}

/// Turns on phone access in the running engine and prints the firewall rule for the chosen addresses.
pub async fn enable_phone(
    phone: &PhoneSetup<'_>,
    context: &FeatureContext<'_>,
    print: &dyn Fn(&str),
) -> io::Result<()> {
    let FeatureContext { env, platform, run, read, .. } = *context;
    let found = if phone.runtime.is_none() { (context.find)().await } else { None };
    let runtime = phone.runtime.or(found.as_ref());
    let runtime = runtime.ok_or_else(|| io::Error::other("ASB is not running. Start it: asb engine start."))?;
    let request = |route, options: RequestOptions| async move {
        let options = RequestOptions { timeout: Duration::from_secs(15), ..options };
        api(runtime, route, options).await.map_err(|error| io::Error::other(error.message))
    };
    let current = request("/api/phone", RequestOptions::default()).await?;
    let addresses = choose_addresses(&current, phone, print)?;
    let list = addresses.iter().map(|address| Lossless::String(address.as_str().into())).collect();
    let mut body = vec![("enabled", Lossless::Bool(true)), ("bindAddresses", Lossless::Array(list))];
    body.extend(current.get("port").map(|port| ("port", port.clone())));
    let options = RequestOptions { method: "POST", body: Some(object(body)), ..RequestOptions::default() };
    let saved = request("/api/phone/settings", options).await?;
    print(&network_text(&saved));
    if platform.is_windows() {
        print("Run this command in an administrator PowerShell to let other machines and phones reach ASB:");
        print(&format!("  {}", firewall_command(&addresses, &shown(saved.get("port")), context.program)));
        print("Windows can already allow asb.exe on private networks; then this rule is not needed.");
    } else if platform == Platform::Linux {
        let rows = items(current.get("addresses"));
        let row = |address: &String| rows.iter().find(|row| shown(row.get("address")) == *address);
        let chosen: Vec<&Lossless> = addresses.iter().filter_map(row).collect();
        let state = firewall_state(env, run, read);
        let rules = linux_firewall_lines(state, &chosen, saved.get("port"), root_command(env, platform)?, env, run);
        rules.lines.iter().for_each(|line| print(line));
    }
    Ok(())
}
