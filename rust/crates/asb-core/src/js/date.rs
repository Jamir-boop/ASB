use std::ffi::OsStr;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::civil;
use jiff::tz::{TimeZone, TimeZoneDatabase};

const DAY_MS: i64 = 86_400_000;
/// The largest time value of a JavaScript Date.
const MAX_TIME_MS: i64 = 8_640_000_000_000_000;
/// A zone file has some KB.
const MAX_ZONE_BYTES: u64 = 1024 * 1024;

/// `Date.now()`
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

/// Days from 1970-01-01 of a proleptic Gregorian date; `month` is 0 to 11.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // A year that starts in March, so that the leap day is its last day.
    let year = if month < 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 10) % 12) + 2) / 5;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468 + day - 1
}

/// Year, month (0 to 11), and day of a number of days from 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12;
    (year_of_era + era * 400 + i64::from(month < 2), month, day)
}

/// `Date.UTC(year, month, day, hours, minutes, seconds, ms)` with the overflow rules of JavaScript (month 12 is the next
/// January), but with no rule for the years 0 to 99.
pub fn utc_ms(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> i64 {
    let days = days_from_civil(year + month.div_euclid(12), month.rem_euclid(12), 1) + day - 1;
    days * DAY_MS + hours * 3_600_000 + minutes * 60_000 + seconds * 1000 + ms
}

/// A Date in local time, as its `get...()` methods give it. `month` is 0 to 11, and `weekday` 0 is Sunday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalFields {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub weekday: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
    pub ms: i64,
}

fn fields(wall_ms: i64) -> LocalFields {
    let days = wall_ms.div_euclid(DAY_MS);
    let time = wall_ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    LocalFields {
        year,
        month,
        day,
        weekday: (days + 4).rem_euclid(7),
        hours: time / 3_600_000,
        minutes: time / 60_000 % 60,
        seconds: time / 1000 % 60,
        ms: time % 1000,
    }
}

/// Reads the time zone now, for the rest of the life of the process. In Node.js, the first local time, the first `toISOString`, and the first `Date`
/// header of an HTTP reply do this, and a parse of a text that names its zone does not.
pub fn keep_time_zone() {
    system_zone();
}

/// The time zone of the system (or `TZ`) at the first use: the process keeps it, as Node.js does. The data of the system comes first. Some
/// systems do not have the older names (`US/Eastern`, `EST5EDT`), which Node.js has in its own data; then the zone comes from the data in this
/// program.
///
/// Accepted differences: Node.js has the standard offset for the whole year for a zone file, and for a rule and a name that only the C library knows
/// (D-18), and it waits with no end for a `TZ` that names a named pipe, which is UTC here (D-39).
///
/// Each zone file goes through `zone_of_file`, because a read by jiff has no limit and waits for a pipe.
fn system_zone() -> &'static TimeZone {
    static ZONE: LazyLock<TimeZone> = LazyLock::new(|| {
        let Some(variable) = std::env::var_os("TZ") else {
            // On Windows, jiff asks the system for the name.
            let zone = if cfg!(windows) { TimeZone::try_system().ok() } else { zone_without_tz() };
            return zone.unwrap_or(TimeZone::UTC);
        };
        zone_of_tz(&variable).unwrap_or(TimeZone::UTC)
    });
    &ZONE
}

/// `None` is UTC.
fn zone_of_tz(variable: &OsStr) -> Option<TimeZone> {
    let path = without_colon(variable);
    // Only an absolute path: ICU and the C library have another folder for the other ones.
    if variable.is_empty() || (path.is_absolute() && is_named_pipe(path)) {
        return None;
    }
    let text = variable.to_string_lossy();
    let whole_name = text.strip_prefix(':').unwrap_or(&text);
    let name = without_folder(whole_name);
    let zone = match ICU_NAMES.iter().find(|(old, _)| *old == name) {
        Some((_, "")) => zone_without_tz(),
        Some((_, new)) => bundled_zone(new),
        None if name != whole_name => zone_of_name(name),
        None => {
            // After a colon, a text is no rule.
            let rule = (whole_name == text).then(|| TimeZone::posix(whole_name).ok()).flatten();
            rule.or_else(|| zone_of_name(name_in_path(whole_name).unwrap_or(whole_name))).or_else(|| zone_of_path(path))
        }
    };
    let of_system = || if can_be_name(&text) { None } else { zone_without_tz() };
    zone.or_else(|| bundled_zone(name)).or_else(of_system).or_else(|| {
        // ICU takes a text that can be a name, but it does not know this one. The same steps are for a system with no zone. Then ICU takes a zone
        // with the standard offset of the C library, which opens the file (`Europe//Madrid`) and knows a rule (`:UTC-3`). A rule with daylight
        // time and no days (`EST5EDT4`) has the days of the USA there.
        zone_of_file(&Path::new("/usr/share/zoneinfo").join(path))
            .or_else(|| TimeZone::posix(whole_name).ok())
            .or_else(|| TimeZone::posix(&format!("{whole_name},M3.2.0,M11.1.0")).ok())
    })
}

/// The path in `TZ`, which can have bytes that are not UTF-8.
#[cfg(unix)]
fn without_colon(variable: &OsStr) -> &Path {
    use std::os::unix::ffi::OsStrExt;
    let bytes = variable.as_bytes();
    Path::new(OsStr::from_bytes(bytes.strip_prefix(b":").unwrap_or(bytes)))
}

#[cfg(not(unix))]
fn without_colon(variable: &OsStr) -> &Path {
    Path::new(variable.to_str().and_then(|text| text.strip_prefix(':')).map_or(variable, OsStr::new))
}

fn zone_without_tz() -> Option<TimeZone> {
    zone_of_path("/etc/localtime".as_ref())
}

/// The name of the zone in `/usr/share/zoneinfo/Asia/Tokyo`.
fn name_in_path(path: &str) -> Option<&str> {
    path.rsplit_once("zoneinfo/").map(|(_, name)| without_folder(name))
}

/// ICU has no zones with leap seconds: `right/` changes nothing.
fn without_folder(name: &str) -> &str {
    ["posix/", "right/"].iter().find_map(|folder| name.strip_prefix(folder)).unwrap_or(name)
}

/// The zone of a file. When it is a link to a file of a zone folder, the name in the link counts, also if the file is not there.
fn zone_of_path(path: &Path) -> Option<TimeZone> {
    let mut link = path.to_path_buf();
    for _ in 0..10 {
        let Ok(target) = std::fs::read_link(&link) else { break };
        if let Some(zone) = target.to_str().and_then(name_in_path).and_then(zone_of_name) {
            return Some(zone);
        }
        link.pop();
        link.push(target);
    }
    zone_of_file(path)
}

/// The zone of a name: from the folder in `TZDIR`, from the folder of the system, or from this program.
fn zone_of_name(name: &str) -> Option<TimeZone> {
    if name.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    let of_system = ["/usr/share/zoneinfo", "/usr/share/lib/zoneinfo", "/etc/zoneinfo"].map(PathBuf::from);
    let of_system = of_system.into_iter().filter(|_| cfg!(unix));
    let own = std::env::var_os("TZDIR").filter(|folder| !folder.is_empty()).map(PathBuf::from);
    let mut folders = own.into_iter().chain(of_system);
    folders.find_map(|folder| zone_of_file(&folder.join(name))).or_else(|| bundled_zone(name))
}

#[cfg(unix)]
fn is_named_pipe(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path).is_ok_and(|info| info.file_type().is_fifo())
}

#[cfg(not(unix))]
fn is_named_pipe(_: &Path) -> bool {
    false
}

/// Only a regular file, and only its first MiB: a read of a pipe can wait with no end, and a device or a very large file takes all memory. The size
/// of the file is not enough for this check: `/proc/self/pagemap` has the size 0 and many GB.
///
/// Node.js reads a file of some GB that starts as a zone file to its end, and the system can end its process. Here, it is that zone.
fn zone_of_file(path: &Path) -> Option<TimeZone> {
    let mut data = Vec::new();
    let file = path.is_file().then(|| File::open(path).ok())??;
    file.take(MAX_ZONE_BYTES).read_to_end(&mut data).ok()?;
    TimeZone::tzif("Local", &data).ok()
}

/// `isValidOlsonID` of ICU: no comma, and digits only at the end, at most two. Without this form, ICU takes the zone of the system. Its four
/// exceptions, `EST5EDT`, `CST6CDT`, `MST7MDT`, and `PST8PDT`, are zones that this program has, so they do not come here.
fn can_be_name(text: &str) -> bool {
    let end = text.trim_start_matches(|char: char| !char.is_ascii_digit() && char != ',');
    end.len() <= 2 && end.bytes().all(|byte| byte.is_ascii_digit())
}

fn bundled_zone(name: &str) -> Option<TimeZone> {
    TimeZoneDatabase::bundled().get(name).ok()
}

/// Names that only ICU has, with the same zone in the data of today. An empty text is the zone of the system: ICU has these names too, but it does
/// not take them from `TZ`, because they have letters after the digit (`can_be_name`).
const ICU_NAMES: [(&str, &str); 15] = [
    ("Canada/East-Saskatchewan", "America/Regina"),
    ("US/Pacific-New", "America/Los_Angeles"),
    ("SystemV/AST4", "Etc/GMT+4"),
    ("SystemV/EST5", "Etc/GMT+5"),
    ("SystemV/CST6", "Etc/GMT+6"),
    ("SystemV/MST7", "Etc/GMT+7"),
    ("SystemV/PST8", "Etc/GMT+8"),
    ("SystemV/YST9", "Etc/GMT+9"),
    ("SystemV/HST10", "Etc/GMT+10"),
    ("SystemV/AST4ADT", ""),
    ("SystemV/EST5EDT", ""),
    ("SystemV/CST6CDT", ""),
    ("SystemV/MST7MDT", ""),
    ("SystemV/PST8PDT", ""),
    ("SystemV/YST9YDT", ""),
];

/// The local fields of a time value in the time zone of the system (or `TZ`). `None` for a time outside the range of a Date, for which each
/// `get...()` method gives NaN.
pub fn local_fields(time_ms: i64) -> Option<LocalFields> {
    local_fields_in(system_zone(), time_ms)
}

pub fn local_fields_in(zone: &TimeZone, time_ms: i64) -> Option<LocalFields> {
    if !(-MAX_TIME_MS..=MAX_TIME_MS).contains(&time_ms) {
        return None;
    }
    let offset = jiff::Timestamp::from_millisecond(time_ms - far_shift(time_ms))
        .map_or(0, |time| i64::from(zone.to_offset(time).seconds()));
    Some(fields(time_ms + offset * 1000))
}

/// jiff has the years to 9999, and the calendar and the clock changes repeat after 400 years: the ms from a year between 0 and 9599
/// that has the same rules.
fn far_shift(time_ms: i64) -> i64 {
    const CYCLE_MS: i64 = 146_097 * DAY_MS;
    const YEAR_0_MS: i64 = -62_167_219_200_000;
    let cycles = (time_ms - YEAR_0_MS).div_euclid(CYCLE_MS);
    (cycles - cycles.clamp(0, 23)) * CYCLE_MS
}

/// `new Date(year, month, day, hours, minutes, seconds, ms).getTime()` with the overflow rules of JavaScript, but with no rule
/// for the years 0 to 99. A time that a clock change skips moves forward, and a repeated time is its first one.
pub fn local_ms(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> i64 {
    local_ms_in(system_zone(), year, month, day, hours, minutes, seconds, ms)
}

#[allow(clippy::too_many_arguments)]
pub fn local_ms_in(
    zone: &TimeZone,
    year: i64,
    month: i64,
    day: i64,
    hours: i64,
    minutes: i64,
    seconds: i64,
    ms: i64,
) -> i64 {
    wall_to_utc(zone, utc_ms(year, month, day, hours, minutes, seconds, ms))
}

fn wall_to_utc(zone: &TimeZone, wall_ms: i64) -> i64 {
    let shift = far_shift(wall_ms);
    let wall = fields(wall_ms - shift);
    let civil = civil::DateTime::new(
        wall.year as i16,
        wall.month as i8 + 1,
        wall.day as i8,
        wall.hours as i8,
        wall.minutes as i8,
        wall.seconds as i8,
        0,
    );
    civil
        .and_then(|civil| zone.to_ambiguous_timestamp(civil).compatible())
        .map_or(wall_ms, |time| time.as_millisecond() + wall.ms + shift)
}

/// `new Date(ms).toISOString()`; `None` where JavaScript throws a `RangeError`.
pub fn to_iso_string(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > MAX_TIME_MS as f64 {
        return None;
    }
    keep_time_zone();
    let date = fields(ms.trunc() as i64);
    let year = match date.year {
        0..=9999 => format!("{:04}", date.year),
        year => format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs()),
    };
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.month + 1,
        date.day,
        date.hours,
        date.minutes,
        date.seconds,
        date.ms
    ))
}

/// `Date.parse(text)`; `None` is NaN. It takes the ISO format and, as V8 does, the older free formats.
pub fn date_parse(text: &str) -> Option<i64> {
    parse_with(system_zone, text)
}

pub fn date_parse_in(zone: &TimeZone, text: &str) -> Option<i64> {
    parse_with(|| zone, text)
}

fn parse_with<'a>(zone: impl FnOnce() -> &'a TimeZone, text: &str) -> Option<i64> {
    let (wall_ms, offset_seconds) = parse_date(text)?;
    let time = match offset_seconds {
        Some(seconds) => wall_ms - seconds * 1000,
        // One day more than the range of a Date, as in V8.
        None if wall_ms.abs() <= MAX_TIME_MS + DAY_MS => wall_to_utc(zone(), wall_ms),
        None => return None,
    };
    (time.abs() <= MAX_TIME_MS).then_some(time)
}

// The date parser of V8 (src/date/dateparser): a tokenizer, a strict ISO reader, and a free reader that takes over at the first
// token that is not ISO. The structure follows V8, because its result for odd input comes from this structure.

#[derive(Clone, Copy, PartialEq)]
enum Token {
    Number {
        value: i64,
        length: usize,
    },
    Symbol(char),
    Month(i64),
    AmPm(i64),
    /// An offset in hours; `short` for the one letter `Z`.
    Zone {
        hours: i64,
        short: bool,
    },
    TimeSeparator,
    Word,
    Space,
    Other,
    End,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

struct Scanner<'a> {
    rest: std::iter::Peekable<std::str::Chars<'a>>,
    current: Token,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        // V8 reads a NUL as the end of the text.
        let text = text.split('\0').next().unwrap_or("");
        let mut scanner = Self { rest: text.chars().peekable(), current: Token::End };
        scanner.current = scanner.scan();
        scanner
    }

    fn next(&mut self) -> Token {
        let next = self.scan();
        std::mem::replace(&mut self.current, next)
    }

    fn skip(&mut self, symbol: char) -> bool {
        let found = self.current == Token::Symbol(symbol);
        if found {
            self.next();
        }
        found
    }

    /// A number of exactly `length` digits.
    fn fixed(&self, length: usize) -> Option<i64> {
        match self.current {
            Token::Number { value, length: digits } if digits == length => Some(value),
            _ => None,
        }
    }

    fn scan(&mut self) -> Token {
        let Some(&char) = self.rest.peek() else { return Token::End };
        if char.is_ascii_digit() {
            let (mut value, mut length, mut significant) = (0, 0, 0);
            while let Some(digit) = self.rest.peek().and_then(|char| char.to_digit(10)) {
                self.rest.next();
                length += 1;
                if digit != 0 || significant > 0 {
                    significant += 1;
                    if significant <= 9 {
                        value = value * 10 + i64::from(digit);
                    }
                }
            }
            return Token::Number { value, length };
        }
        if is_word_char(char) {
            let mut word = String::new();
            let mut length = 0;
            while let Some(&char) = self.rest.peek() {
                if !is_word_char(char) {
                    break;
                }
                self.rest.next();
                if length < 3 {
                    word.push(char.to_ascii_lowercase());
                }
                length += char.len_utf16();
            }
            return keyword(&word, length);
        }
        self.rest.next();
        match char {
            ':' | '-' | '+' | '.' | ')' => Token::Symbol(char),
            '(' => {
                let mut open = 1;
                while open > 0 {
                    match self.rest.next() {
                        Some('(') => open += 1,
                        Some(')') => open -= 1,
                        Some(_) => {}
                        None => break,
                    }
                }
                Token::Other
            }
            char if super::is_white_space(char) => Token::Space,
            _ => Token::Other,
        }
    }
}

/// For V8, the two line separators are no white space here, so they are a part of a word.
fn is_word_char(char: char) -> bool {
    char >= 'A' && (!super::is_white_space(char) || matches!(char, '\u{2028}' | '\u{2029}'))
}

fn keyword(word: &str, length: usize) -> Token {
    if let Some(month) = MONTHS.iter().position(|month| *month == word) {
        return Token::Month(month as i64 + 1);
    }
    if length > 3 {
        return Token::Word;
    }
    let hours = match word {
        "am" => return Token::AmPm(0),
        "pm" => return Token::AmPm(12),
        "t" => return Token::TimeSeparator,
        "ut" | "utc" | "z" | "gmt" => 0,
        "cdt" | "est" => -5,
        "cst" | "mdt" => -6,
        "edt" => -4,
        "mst" | "pdt" => -7,
        "pst" => -8,
        _ => return Token::Word,
    };
    Token::Zone { hours, short: length == 1 }
}

/// The first three digits of a fraction. V8 counts at most 9 digits.
fn milliseconds(value: i64, length: usize) -> i64 {
    match length {
        1 => value * 100,
        2 => value * 10,
        _ => value / 10_i64.pow(length.min(9) as u32 - 3),
    }
}

#[derive(Default)]
struct Parts {
    day: Vec<i64>,
    month: Option<i64>,
    iso: bool,
    time: Vec<i64>,
    half_day: Option<i64>,
    sign: Option<i64>,
    hour: Option<i64>,
    minute: Option<i64>,
}

impl Parts {
    fn add_day(&mut self, value: i64) -> Option<()> {
        (self.day.len() < 3).then(|| self.day.push(value))
    }

    fn add_time(&mut self, value: i64) -> Option<()> {
        (self.time.len() < 4).then(|| self.time.push(value))
    }

    /// The last part of a time. V8 drops a part too many here.
    fn finish_time(&mut self, value: i64) {
        self.time.push(value);
        self.time.resize(4, 0);
    }

    fn expects_time(&self, value: i64) -> bool {
        match self.time.len() {
            1 | 2 => (0..60).contains(&value),
            3 => (0..1000).contains(&value),
            _ => false,
        }
    }

    fn set_zone(&mut self, hours: i64) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        self.hour = Some(hours.abs());
        self.minute = Some(0);
    }

    /// The wall time in ms and the offset in seconds.
    fn finish(mut self) -> Option<(i64, Option<i64>)> {
        if self.day.is_empty() {
            return None;
        }
        self.day.resize(3, 1);
        let [first, second, third] = [self.day[0], self.day[1], self.day[2]];
        let is_day = |value: i64| (1..=31).contains(&value);
        let (mut year, month, day) = match self.month {
            None if self.iso || !is_day(first) => (first, second, third),
            None => (third, first, second),
            Some(month) if !is_day(first) => (first, month, second),
            Some(month) => (second, month, first),
        };
        if !self.iso {
            year += match year {
                0..50 => 2000,
                50..100 => 1900,
                _ => 0,
            };
        }
        // V8 has no date outside of these years.
        if !(1..=12).contains(&month) || !is_day(day) || year.abs() > 1_000_000 {
            return None;
        }

        self.time.resize(4, 0);
        let [mut hour, minute, second, ms] = [self.time[0], self.time[1], self.time[2], self.time[3]];
        if let Some(offset) = self.half_day {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let valid = (0..24).contains(&hour)
            && (0..60).contains(&minute)
            && (0..60).contains(&second)
            && (0..1000).contains(&ms);
        if !valid && (hour, minute, second, ms) != (24, 0, 0, 0) {
            return None;
        }

        // V8 has a 32-bit number here, and refuses an offset that is too large for it.
        let seconds = (self.hour.unwrap_or(0) * 3600 + self.minute.unwrap_or(0) * 60) as u32;
        let seconds = i64::from(i32::try_from(seconds).ok()?);
        Some((utc_ms(year, month - 1, day, hour, minute, second, ms), self.sign.map(|sign| sign * seconds)))
    }
}

/// The ISO part: the token where the free reader goes on, or `None` for a date that no reader takes.
fn parse_iso(scanner: &mut Scanner, parts: &mut Parts) -> Option<Token> {
    if let Token::Symbol(sign @ ('+' | '-')) = scanner.current {
        let sign_token = scanner.next();
        let Some(year) = scanner.fixed(6) else { return Some(sign_token) };
        scanner.next();
        if sign == '-' && year == 0 {
            return Some(sign_token);
        }
        parts.add_day(if sign == '-' { -year } else { year })?;
    } else if let Some(year) = scanner.fixed(4) {
        scanner.next();
        parts.add_day(year)?;
    } else {
        return Some(scanner.next());
    }
    for max in [12, 31] {
        if !scanner.skip('-') {
            break;
        }
        let Some(value) = scanner.fixed(2).filter(|value| (1..=max).contains(value)) else {
            return Some(scanner.next());
        };
        scanner.next();
        parts.add_day(value)?;
    }

    if scanner.current != Token::TimeSeparator {
        if scanner.current != Token::End {
            return Some(scanner.next());
        }
    } else {
        scanner.next();
        let hour = scanner.fixed(2).filter(|hour| *hour <= 24)?;
        scanner.next();
        parts.add_time(hour)?;
        let limit = if hour == 24 { 1 } else { 60 };
        if !scanner.skip(':') {
            return None;
        }
        let minute = scanner.fixed(2).filter(|minute| *minute < limit)?;
        scanner.next();
        parts.add_time(minute)?;
        if scanner.skip(':') {
            let second = scanner.fixed(2).filter(|second| *second < limit)?;
            scanner.next();
            parts.add_time(second)?;
            if scanner.skip('.') {
                let Token::Number { value, length } = scanner.next() else { return None };
                if hour == 24 && value > 0 {
                    return None;
                }
                parts.add_time(milliseconds(value, length))?;
            }
        }
        match scanner.current {
            Token::Zone { short: true, .. } => {
                scanner.next();
                parts.set_zone(0);
            }
            Token::Symbol(sign @ ('+' | '-')) => {
                scanner.next();
                parts.sign = Some(if sign == '+' { 1 } else { -1 });
                let (hour, minute) = if let Some(both) = scanner.fixed(4) {
                    (both / 100, both % 100)
                } else {
                    let hour = scanner.fixed(2)?;
                    scanner.next();
                    if !scanner.skip(':') {
                        return None;
                    }
                    (hour, scanner.fixed(2)?)
                };
                scanner.next();
                if hour >= 24 || minute >= 60 {
                    return None;
                }
                parts.hour = Some(hour);
                parts.minute = Some(minute);
            }
            _ => {}
        }
        if scanner.current != Token::End {
            return None;
        }
    }
    // A date without a time is UTC, and a date with a time and no zone is local.
    if parts.hour.is_none() && parts.time.is_empty() {
        parts.set_zone(0);
    }
    parts.iso = true;
    Some(Token::End)
}

fn parse_date(text: &str) -> Option<(i64, Option<i64>)> {
    let mut scanner = Scanner::new(text);
    let mut parts = Parts::default();
    let mut token = parse_iso(&mut scanner, &mut parts)?;
    let mut has_number = !parts.day.is_empty();
    while token != Token::End {
        match token {
            Token::Number { value, .. } => {
                has_number = true;
                if scanner.skip(':') {
                    if scanner.skip(':') {
                        if !parts.time.is_empty() {
                            return None;
                        }
                        parts.add_time(value)?;
                        parts.add_time(0)?;
                    } else {
                        parts.add_time(value)?;
                        scanner.skip('.');
                    }
                } else if scanner.skip('.') && parts.expects_time(value) {
                    parts.add_time(value)?;
                    let Token::Number { value, length } = scanner.next() else { return None };
                    parts.finish_time(milliseconds(value, length));
                } else if parts.hour.is_some() && parts.minute.is_none() && (0..60).contains(&value) {
                    parts.minute = Some(value);
                } else if parts.expects_time(value) {
                    parts.finish_time(value);
                    if !matches!(
                        scanner.current,
                        Token::End | Token::Space | Token::Zone { short: true, .. } | Token::Symbol('+' | '-')
                    ) {
                        return None;
                    }
                } else {
                    parts.add_day(value)?;
                    scanner.skip('-');
                }
            }
            Token::AmPm(offset) if !parts.time.is_empty() => parts.half_day = Some(offset),
            Token::Month(month) => {
                parts.month = Some(month);
                scanner.skip('-');
            }
            Token::Zone { hours, .. } if has_number => parts.set_zone(hours),
            // A word is allowed only before the first number, and not directly before it.
            Token::AmPm(_) | Token::Zone { .. } | Token::TimeSeparator | Token::Word => {
                if has_number || matches!(scanner.current, Token::Number { .. }) {
                    return None;
                }
            }
            Token::Symbol(sign @ ('+' | '-'))
                if !parts.time.is_empty() || (parts.hour, parts.minute) == (Some(0), Some(0)) =>
            {
                parts.sign = Some(if sign == '+' { 1 } else { -1 });
                let (value, length) = match scanner.current {
                    Token::Number { value, length } => {
                        scanner.next();
                        (value, length)
                    }
                    _ => (0, 0),
                };
                has_number = true;
                (parts.hour, parts.minute) = match length {
                    _ if scanner.current == Token::Symbol(':') => (Some(value), None),
                    1 | 2 => (Some(value), Some(0)),
                    3 | 4 => (Some(value / 100), Some(value % 100)),
                    _ => return None,
                };
            }
            Token::Symbol('+' | '-' | ')') if has_number => return None,
            _ => {}
        }
        token = scanner.next();
    }
    parts.finish()
}
