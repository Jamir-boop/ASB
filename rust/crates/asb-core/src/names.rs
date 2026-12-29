//! The names of the machines and phones of a group (`src/machine-group.mjs`).

use std::collections::HashSet;

/// A machine name: `^[A-Za-z0-9][A-Za-z0-9._-]{0,31}$`.
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.starts_with(|char: char| char.is_ascii_alphanumeric())
        && name.chars().all(is_name_char)
}

/// A phone name: 1 to 64 code points and no control character.
pub fn valid_phone_name(name: &str) -> bool {
    (1..=64).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}

fn is_name_char(char: char) -> bool {
    char.is_ascii_alphanumeric() || matches!(char, '.' | '_' | '-')
}

/// The host name with only name characters, cut to 32, with -2, -3, and so on while the name is taken (case-insensitive).
pub fn suggest_name<'a>(host_name: &str, taken: impl IntoIterator<Item = &'a str>) -> String {
    let used: HashSet<String> = taken.into_iter().map(str::to_lowercase).collect();
    let name: String = host_name.chars().filter(|char| is_name_char(*char)).collect();
    let base = name.trim_start_matches(['.', '_', '-']);
    let base = if base.is_empty() { "machine" } else { &base[..base.len().min(32)] };
    if !used.contains(&base.to_lowercase()) {
        return base.to_owned();
    }
    let mut number = 2;
    loop {
        let suffix = format!("-{number}");
        let name = format!("{}{suffix}", &base[..base.len().min(32 - suffix.len())]);
        if !used.contains(&name.to_lowercase()) {
            return name;
        }
        number += 1;
    }
}
