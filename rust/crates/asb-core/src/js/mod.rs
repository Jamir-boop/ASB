//! JSON, numbers, texts, and times with the rules of the apps whose files ASB reads.

mod collate;
mod date;
mod json;
mod number;
mod string;

pub use collate::{locale_compare, locale_compare_in, locale_compare_numeric, user_locale};
pub use date::{
    LocalFields, date_parse, local_fields, local_fields_in, local_ms, local_ms_in, now_ms, to_iso_string, utc_ms,
};
pub use json::{parse, parse_strict, stringify, stringify_pretty};
pub use number::{is_object, number, number_of, parse_int, parse_number};
pub use string::{
    collapse_white_space, is_white_space, string_of, trim, truthy, utf16_compare, utf16_len, utf16_slice,
};
