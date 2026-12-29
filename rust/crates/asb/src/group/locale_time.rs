//! `toLocaleString()`, `toLocaleDateString()`, and `toLocaleTimeString()` of a Date, in the language of the process.
//!
//! No used crate has these forms, so the table is from Node.js itself: `tests/fixtures/make-locale-times.mjs` asks it for each locale that ICU knows.
//! A locale fixes the form, the digits, the 12 or 24 hours, and the calendar (Buddhist in Thailand, Persian in Iran and Afghanistan).

use asb_core::js::{self, LocalFields};

/// Four blocks with an empty line between them: the regions of each kind after the first one, the forms, the languages, and the other names of regions
/// and languages (`LocaleTimes::of`).
const TABLE: &str = include_str!("locale-times.txt");

/// The form of one locale. A pattern has `%y %m %d %h %n %s`, with `%0` for two digits, and `%a` for the word of the half of the day.
pub struct LocaleTimes {
    calendar: &'static str,
    is_12_hours: bool,
    zero: char,
    am: &'static str,
    pm: &'static str,
    date: &'static str,
    time: &'static str,
    both: &'static str,
}

impl LocaleTimes {
    /// The form of a locale such as `es-MX` or `sr-Latn-RS`. ICU ignores a variant, and it takes a text that is no locale as the one with no language.
    /// shortcut: keywords (`en-US-u-hc-h23`) and a variant after an old name (`zh_yue@x`) do not count; no system has such a locale.
    pub fn of(locale: &str) -> Self {
        let mut blocks = TABLE.split("\n\n").map(|block| block.lines().filter(|line| !line.starts_with('#')));
        let mut lines = || blocks.next().into_iter().flatten().collect::<Vec<_>>();
        let (kinds, forms, languages, aliases) = (lines(), lines(), lines(), lines());
        let alias_of = |row: usize, name: &str| {
            let mut pairs = aliases.get(row)?.split(',').filter_map(|pair| pair.split_once(':'));
            pairs.find(|(other, _)| *other == name).map(|(_, name)| name)
        };
        // Node.js has no locale `c`, and falls back to this one.
        let locale = if locale == "c" { "en-US" } else { alias_of(1, &locale.to_ascii_lowercase()).unwrap_or(locale) };
        let is_letters = |part: &str| part.bytes().all(|byte| byte.is_ascii_alphabetic());
        let mut parts = locale.split('-').peekable();
        let language = parts.next().unwrap_or("").to_ascii_lowercase();
        let is_language = matches!(language.len(), 2..=8) && is_letters(&language) && language != "root";
        let language = if is_language { language } else { "und".to_owned() };
        let script = parts.next_if(|part| part.len() == 4 && is_letters(part)).map(|script| {
            let (first, rest) = script.split_at(1);
            format!("{language}-{}{}", first.to_ascii_uppercase(), rest.to_ascii_lowercase())
        });
        let region = parts.next().map(str::to_ascii_uppercase).and_then(|part| match part.len() {
            2 if is_letters(&part) => Some(part),
            3 if is_letters(&part) => alias_of(0, &part).map(str::to_owned),
            3 if part.bytes().all(|byte| byte.is_ascii_digit()) => Some(part),
            _ => None,
        });

        let row_of = |name: &str| {
            languages
                .iter()
                .find_map(|row| row.split_once(' ').filter(|(names, _)| has(names, name)).map(|(_, row)| row))
        };
        let form_of =
            |number: &str| number.parse::<usize>().ok().and_then(|number| forms.get(number)).map_or("", |form| form);
        let hours_of = |number: &str| form_of(number).split('|').next();
        let first_of = |row: &'static str| row.split([',', ' ']).next().unwrap_or("");
        let root = row_of("xx").unwrap_or("");
        let row = row_of(script.as_deref().unwrap_or(&language));
        let mut fields = row.unwrap_or(root).split(' ');
        let mut usual = fields.next().unwrap_or("").split(',');
        let number = match (&region, row) {
            (None, Some(row)) => Some(first_of(row)),
            // A script with no row has the root form with the hours and the calendar of the language.
            (None, None) => {
                let hours = hours_of(first_of(row_of(&language).unwrap_or(root)));
                usual.find(|number| hours_of(number) == hours)
            }
            (Some(region), _) => {
                let own = fields.find_map(|field| field.split_once(':').filter(|(_, regions)| has(regions, region)));
                let kind = 1 + kinds.iter().position(|regions| has(regions, region)).map_or(0, |kind| kind + 1);
                own.map(|(number, _)| number).or_else(|| usual.nth(kind))
            }
        };
        let form = form_of(number.unwrap_or(""));
        let mut parts = form.split('|');
        let mut next = || parts.next().unwrap_or("");
        let (hours, calendar) = next().split_once(' ').unwrap_or_default();
        let zero = next().chars().next().unwrap_or('0');
        Self {
            calendar,
            is_12_hours: hours == "h12",
            zero,
            am: next(),
            pm: next(),
            date: next(),
            time: next(),
            both: next(),
        }
    }

    /// `toLocaleDateString()`; `None` is a Date with no time.
    pub fn date(&self, time: Option<LocalFields>) -> String {
        self.text(self.date, time)
    }

    /// `toLocaleTimeString()`
    pub fn time(&self, time: Option<LocalFields>) -> String {
        self.text(self.time, time)
    }

    /// `toLocaleString()`
    pub fn date_and_time(&self, time: Option<LocalFields>) -> String {
        self.text(self.both, time)
    }

    fn text(&self, pattern: &str, time: Option<LocalFields>) -> String {
        let Some(fields) = time else { return "Invalid Date".to_owned() };
        let (year, month, day) = match self.calendar {
            "persian" => {
                persian_date(js::utc_ms(fields.year, fields.month, fields.day, 0, 0, 0, 0).div_euclid(86_400_000))
            }
            "buddhist" => (fields.year + 543, fields.month + 1, fields.day),
            _ => (fields.year, fields.month + 1, fields.day),
        };
        let hours = if self.is_12_hours { (fields.hours + 11) % 12 + 1 } else { fields.hours };
        let mut text = String::new();
        let mut parts = pattern.split('%');
        text.push_str(parts.next().unwrap_or(""));
        for part in parts {
            let (width, part) = part.strip_prefix('0').map_or((1, part), |part| (2, part));
            let mut chars = part.chars();
            let value = match chars.next() {
                Some('y') => year,
                Some('m') => month,
                Some('d') => day,
                Some('h') => hours,
                Some('n') => fields.minutes,
                Some('s') => fields.seconds,
                _ => {
                    text.push_str(if fields.hours < 12 { self.am } else { self.pm });
                    text.push_str(chars.as_str());
                    continue;
                }
            };
            text.extend(format!("{value:0width$}").chars().map(|digit| self.digit(digit)));
            text.push_str(chars.as_str());
        }
        text
    }

    fn digit(&self, char: char) -> char {
        char.to_digit(10).and_then(|digit| char::from_u32(u32::from(self.zero) + digit)).unwrap_or(char)
    }
}

/// A list with commas has this name.
fn has(list: &str, name: &str) -> bool {
    list.split(',').any(|item| item == name)
}

/// The Persian years that ICU starts one day before its cycle of 33 years does (`NON_LEAP_YEARS` of ICU has the year before each of them).
const EARLY_PERSIAN_YEARS: [i64; 78] = [
    1503, 1602, 1635, 1668, 1701, 1734, 1767, 1800, 1833, 1866, 1899, 1932, 1965, 1998, 2031, 2060, 2064, 2097, 2130,
    2159, 2163, 2192, 2196, 2225, 2229, 2258, 2262, 2291, 2295, 2324, 2328, 2357, 2361, 2390, 2394, 2423, 2427, 2456,
    2460, 2489, 2493, 2522, 2526, 2555, 2559, 2588, 2592, 2621, 2625, 2654, 2658, 2687, 2691, 2720, 2724, 2749, 2753,
    2757, 2782, 2786, 2790, 2819, 2823, 2848, 2852, 2856, 2881, 2885, 2889, 2914, 2918, 2922, 2947, 2951, 2955, 2980,
    2984, 2988,
];

/// Year, month, and day of the Persian calendar of ICU for a number of days from 1970-01-01.
fn persian_date(days: i64) -> (i64, i64, i64) {
    const FIRST_DAY: i64 = 1_948_320 - 2_440_588;
    let since = days - FIRST_DAY;
    let start_of =
        |year: i64| 365 * (year - 1) + (8 * year + 21).div_euclid(33) - i64::from(EARLY_PERSIAN_YEARS.contains(&year));
    let year = (33 * since + 3).div_euclid(12_053) + 1;
    let year = if since >= start_of(year + 1) { year + 1 } else { year };
    let day = since - start_of(year);
    let (month, before) = if day < 186 { (day / 31, day / 31 * 31) } else { ((day - 6) / 30, (day - 6) / 30 * 30 + 6) };
    (year, month + 1, day - before + 1)
}
