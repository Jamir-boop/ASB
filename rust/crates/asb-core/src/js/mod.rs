//! The JavaScript semantics that the baseline depends on. The expected values of the tests come from Node.js.

mod collate;
mod date;
mod json;
mod json_error;
mod lossless;
mod number;
mod string;
mod units;

pub use collate::{locale_compare, locale_compare_in, locale_compare_numeric, user_locale};
pub use date::{
    LocalFields, date_parse, date_parse_in, keep_time_zone, local_fields, local_fields_in, local_ms, local_ms_in,
    now_ms, to_iso_string, utc_ms,
};
pub use json::{
    parse, parse_lossless, read_lossless, stringify, stringify_lossless, stringify_pretty, stringify_pretty_lossless,
};
pub use json_error::JsonSyntaxError;
pub(crate) use json_error::first_unit;
pub use lossless::Lossless;
pub use number::{is_object, number, number_of, number_text, parse_int, parse_number, try_number_of};
pub(crate) use string::inspect_text;
use string::to_primitive;
pub use string::{
    NoPrimitive, collapse_white_space, is_white_space, string_of, trim, truthy, try_string_of, utf16_compare,
    utf16_len, utf16_slice,
};
pub use units::{Units, UriMalformed};
