use std::cmp::Ordering;
use std::sync::LazyLock;

use icu_collator::options::CollatorOptions;
use icu_collator::preferences::CollationNumericOrdering;
use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;

fn collator(locale: &str, numeric: bool) -> CollatorBorrowed<'static> {
    let locale = Locale::try_from_str(locale).unwrap_or(Locale::UNKNOWN);
    let mut preferences = CollatorPreferences::from(&locale);
    preferences.numeric_ordering = numeric.then_some(CollationNumericOrdering::True);
    Collator::try_new(preferences, CollatorOptions::default()).expect("the collation data is part of the program")
}

/// The locale of the process, from the variables that ICU reads in Node: `es_MX.UTF-8` gives `es-MX`. The first one that is set counts,
/// also when it is empty (then the order is the one without a language).
#[cfg(any(not(windows), test))]
fn process_locale(variable: impl Fn(&str) -> Option<String>) -> String {
    let value = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(variable).unwrap_or_else(|| "C".into());
    match value.split(['.', '@']).next().unwrap_or("") {
        "" => "und".into(),
        "C" | "POSIX" => "en-US".into(),
        name => name.replace('_', "-"),
    }
}

/// The locale of the user, for example `es-MX`, from the variables of the process.
#[cfg(not(windows))]
pub fn user_locale(variable: impl Fn(&str) -> Option<String>) -> String {
    process_locale(variable)
}

/// On Windows, ICU reads no variable: it takes the locale that the user set in Windows, for example `es-MX`.
/// shortcut: a user setting for another sort order (`de-DE_phoneb`) gives the usual order of the language; map the name if a user has one.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn user_locale(_: impl Fn(&str) -> Option<String>) -> String {
    let mut name = [0_u16; 85]; // LOCALE_NAME_MAX_LENGTH
    // std has no call for the user locale. Windows writes at most the given number of units, with a NUL at the end.
    let length =
        unsafe { windows_sys::Win32::Globalization::GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
    let text = String::from_utf16_lossy(&name[..usize::try_from(length).unwrap_or(0).saturating_sub(1)]);
    match text.split('_').next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => "en-US".to_owned(),
    }
}

fn process_collator(numeric: bool) -> CollatorBorrowed<'static> {
    collator(&user_locale(|name| std::env::var(name).ok()), numeric)
}

static DEFAULT: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| process_collator(false));
static NUMERIC: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| process_collator(true));

/// `a.localeCompare(b)`
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    DEFAULT.compare(a, b)
}

/// `a.localeCompare(b, undefined, { numeric: true })`
pub fn locale_compare_numeric(a: &str, b: &str) -> Ordering {
    NUMERIC.compare(a, b)
}

/// `a.localeCompare(b, locale, { numeric })`, for tests that must not depend on the locale of the process.
pub fn locale_compare_in(locale: &str, numeric: bool, a: &str, b: &str) -> Ordering {
    collator(locale, numeric).compare(a, b)
}

#[cfg(test)]
mod tests {
    use super::process_locale;

    /// `Intl.DateTimeFormat().resolvedOptions().locale` of Node.js 24 with only these variables.
    #[test]
    fn the_process_locale_is_the_one_of_node() {
        for (variables, expected) in [
            (&[][..], "en-US"),
            (&[("LANG", "C.UTF-8")], "en-US"),
            (&[("LANG", "es_MX.UTF-8")], "es-MX"),
            (&[("LC_MESSAGES", "sv_SE"), ("LANG", "en_US")], "sv-SE"),
            (&[("LC_ALL", "POSIX"), ("LANG", "sv_SE")], "en-US"),
            (&[("LC_ALL", ""), ("LANG", "sv_SE")], "und"),
        ] {
            let variable =
                |name: &str| variables.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned());
            assert_eq!(process_locale(variable), expected, "{variables:?}");
        }
    }
}
